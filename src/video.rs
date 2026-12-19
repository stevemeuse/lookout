//! GStreamer playback: RTSP in, NVDEC decode, GTK paintable out.
//!
//! Pipeline: uridecodebin3 (rtspsrc, depay, decoder) -> videoconvert -> gtk4paintablesink.
//! gtk4paintablesink shares GTK's GL context with nvh264dec/nvh265dec, so with
//! a desktop GL context (see main.rs) frames stay on the GPU as GL textures
//! all the way to the screen. glsinkbin is deliberately not used: its GL
//! elements fail to find a context in this setup.
//!
//! All pipelines share one CUDA context (see `share_cuda_context`): with one
//! context per pipeline, a 9-camera grid used about 180 MB of GPU memory per
//! camera.

use anyhow::{anyhow, Context, Result};
use gst::prelude::*;
use gtk::{gdk, glib};

use crate::camera::Credentials;

/// RTSP jitter buffer, in milliseconds. Low for live viewing on a LAN.
const RTSP_LATENCY_MS: u32 = 100;

/// GStreamer's context type for the nvcodec elements' CUDA context.
const CUDA_CONTEXT_TYPE: &str = "gst.cuda.context";

/// The first CUDA context any pipeline created, handed to all later ones.
static CUDA_CONTEXT: std::sync::Mutex<Option<gst::Context>> = std::sync::Mutex::new(None);

/// Runs on GStreamer's streaming threads: answer decoders that ask for a
/// CUDA context with the shared one, and remember the first one created.
/// Pipelines that start at the very same moment may still each create one.
fn share_cuda_context(message: &gst::Message) {
    let mut shared = CUDA_CONTEXT.lock().unwrap_or_else(|p| p.into_inner());
    match message.view() {
        gst::MessageView::NeedContext(need) if need.context_type() == CUDA_CONTEXT_TYPE => {
            if let (Some(context), Some(element)) = (
                shared.as_ref(),
                message.src().and_then(|s| s.downcast_ref::<gst::Element>()),
            ) {
                element.set_context(context);
            }
        }
        gst::MessageView::HaveContext(have) => {
            let context = have.context();
            if shared.is_none() && context.context_type() == CUDA_CONTEXT_TYPE {
                *shared = Some(context);
            }
        }
        _ => {}
    }
}

/// Make decodebin pick the NVIDIA decoders before the software ones.
///
/// Set `LOOKOUT_HWDEC=0` to force software decoding (useful for debugging).
pub fn prefer_hardware_decoders() {
    if std::env::var("LOOKOUT_HWDEC").as_deref() == Ok("0") {
        return;
    }
    let registry = gst::Registry::get();
    for name in ["nvh264dec", "nvh265dec"] {
        if let Some(feature) = registry.lookup_feature(name) {
            feature.set_rank(gst::Rank::PRIMARY + 1);
        }
    }
}

/// A playing stream and the paintable a `gtk::Picture` can show.
pub struct Player {
    pipeline: gst::Pipeline,
    pub paintable: gdk::Paintable,
    bus_watch: Option<gst::bus::BusWatchGuard>,
}

impl Player {
    pub fn new(uri: &str, credentials: Option<Credentials>) -> Result<Self> {
        let gtksink = gst::ElementFactory::make("gtk4paintablesink")
            .build()
            .context("gtk4paintablesink is not available")?;
        let paintable = gtksink.property::<gdk::Paintable>("paintable");

        // videoconvert passes GL frames through untouched, and converts
        // software-decoded formats the sink cannot take (e.g. 10-bit 4:4:4).
        let sink = gst::Bin::new();
        let convert = gst::ElementFactory::make("videoconvert").build()?;
        sink.add_many([&convert, &gtksink])?;
        convert.link(&gtksink)?;
        let pad = convert.static_pad("sink").expect("videoconvert has a sink pad");
        sink.add_pad(&gst::GhostPad::with_target(&pad)?)?;

        let decodebin = gst::ElementFactory::make("uridecodebin3")
            .property("uri", uri)
            .build()?;
        decodebin.connect("source-setup", false, move |args| {
            let source = args[1].get::<gst::Element>().expect("source-setup gives an element");
            configure_rtsp_source(&source, credentials.as_ref());
            None
        });

        let pipeline = gst::Pipeline::new();
        pipeline.add_many([&decodebin, sink.upcast_ref()])?;

        // uridecodebin3 creates its pads once the streams are known.
        let sink_weak = sink.downgrade();
        let pipeline_weak = pipeline.downgrade();
        decodebin.connect_pad_added(move |_, pad| {
            let (Some(sink), Some(pipeline)) = (sink_weak.upgrade(), pipeline_weak.upgrade()) else { return };
            let is_video = pad
                .current_caps()
                .or_else(|| Some(pad.query_caps(None)))
                .and_then(|caps| caps.structure(0).map(|s| s.name().starts_with("video/")))
                .unwrap_or(false)
                || pad.name().starts_with("video");
            let sink_pad = sink.static_pad("sink").expect("sink has a sink pad");
            if is_video && !sink_pad.is_linked() {
                if let Err(err) = pad.link(&sink_pad) {
                    eprintln!("lookout: failed to link video pad: {err:?}");
                }
            } else {
                // Audio (Reolink streams carry AAC) or a second video stream:
                // an unlinked pad makes rtspsrc stop with "not-linked", so
                // discard its data instead.
                discard(&pipeline, pad);
            }
        });

        Ok(Self { pipeline, paintable, bus_watch: None })
    }

    /// Start playing. `on_error` is called on the GTK main thread with a
    /// message suitable for showing to the user, on an error or when the
    /// stream ends.
    pub fn play(&mut self, on_error: impl Fn(String) + 'static) -> Result<()> {
        let bus = self.pipeline.bus().ok_or_else(|| anyhow!("pipeline has no bus"))?;
        bus.set_sync_handler(|_, message| {
            share_cuda_context(message);
            gst::BusSyncReply::Pass
        });
        let watch = bus.add_watch_local(move |_, msg| {
            match msg.view() {
                gst::MessageView::Error(err) => {
                    let message = user_message(&err);
                    eprintln!("lookout: {message} ({:?})", err.debug());
                    on_error(message);
                }
                // A live camera stream should never end: treat it as a failure.
                gst::MessageView::Eos(_) => on_error("the stream ended".into()),
                _ => {}
            }
            glib::ControlFlow::Continue
        })?;
        self.bus_watch = Some(watch);
        self.pipeline.set_state(gst::State::Playing)?;
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.bus_watch.take();
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Turn a GStreamer error into something a user can act on.
fn user_message(err: &gst::message::Error) -> String {
    let error = err.error();
    let debug = err.debug().map(|d| d.to_string()).unwrap_or_default();
    if error.matches(gst::ResourceError::NotAuthorized) || debug.contains("Unauthorized (401)") {
        // The UI recognizes this exact text to flag the camera's login.
        crate::onvif::NotAuthorized.to_string()
    } else {
        error.to_string()
    }
}

/// Link `pad` to a new fakesink that drops everything.
fn discard(pipeline: &gst::Pipeline, pad: &gst::Pad) {
    let result = (|| -> Result<()> {
        let fakesink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .property("async", false)
            .build()?;
        pipeline.add(&fakesink)?;
        let sink_pad = fakesink.static_pad("sink").context("fakesink has no sink pad")?;
        pad.link(&sink_pad)?;
        fakesink.sync_state_with_parent()?;
        Ok(())
    })();
    if let Err(err) = result {
        eprintln!("lookout: could not discard pad {}: {err:#}", pad.name());
    }
}

fn configure_rtsp_source(source: &gst::Element, credentials: Option<&Credentials>) {
    if source.factory().map(|f| f.name()) != Some("rtspsrc".into()) {
        return;
    }
    source.set_property("latency", RTSP_LATENCY_MS);
    // Reolink cameras are much more reliable over TCP than UDP.
    source.set_property_from_str("protocols", "tcp");
    if let Some(c) = credentials {
        source.set_property("user-id", &c.username);
        source.set_property("user-pw", &c.password);
    }
}
