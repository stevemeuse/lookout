//! GStreamer playback: RTSP in, hardware decode, GTK paintable out.
//!
//! Pipeline: uridecodebin3 (rtspsrc, depay, decoder) -> videoconvert -> gtk4paintablesink.
//! The decoder is NVDEC (nvh264dec/nvh265dec) on NVIDIA, VA-API (vah264dec/
//! vah265dec: Intel and AMD) otherwise, and software as the last resort (see
//! `choose_decoders`).
//!
//! How frames reach GTK (logged per stream, see `Player::decoder`):
//! - VA-API: as DMA-BUF (gst-plugin-gtk4's `dmabuf` feature) when GTK's display
//!   can import the decoder's layout (DRM modifier), i.e. when the same GPU
//!   decodes and drives the screen; otherwise copied through system memory.
//! - NVDEC and software: system memory. Any GStreamer GL element (NVDEC's GL
//!   output, glupload, glcolorconvert, glsinkbin) needs a GL context shared
//!   with GTK's, and GStreamer 1.24 cannot share with GTK 4.14's config-less
//!   EGL context ("wrapped context could not retrieve config", EGL_BAD_CONTEXT).
//!   The sink would also take GL frames only as RGBA, while NVDEC gives NV12.
//!
//! All pipelines share one CUDA context and one VA display (see
//! `share_context`): with one CUDA context per pipeline, a 9-camera grid used
//! about 180 MB of GPU memory per camera.

use anyhow::{anyhow, Context, Result};
use gst::prelude::*;
use gtk::{gdk, glib};

use crate::camera::Credentials;

/// RTSP jitter buffer, in milliseconds. Low for live viewing on a LAN.
const RTSP_LATENCY_MS: u32 = 100;

/// Context types shared by all pipelines: the nvcodec elements' CUDA
/// context and the VA elements' display.
const SHARED_CONTEXT_TYPES: [&str; 2] = ["gst.cuda.context", "gst.va.display.handle"];

/// The first context of each shared type any pipeline created, handed to all later ones.
static SHARED_CONTEXTS: std::sync::Mutex<Vec<gst::Context>> = std::sync::Mutex::new(Vec::new());

/// Runs on GStreamer's streaming threads: answer decoders that ask for a
/// shared context type with the one already made, and remember the first
/// one of each type. Pipelines that start at the very same moment may still
/// each create one.
fn share_context(message: &gst::Message) {
    let mut shared = SHARED_CONTEXTS.lock().unwrap_or_else(|p| p.into_inner());
    match message.view() {
        gst::MessageView::NeedContext(need) if SHARED_CONTEXT_TYPES.contains(&need.context_type()) => {
            let context = shared.iter().find(|c| c.context_type() == need.context_type());
            if let (Some(context), Some(element)) =
                (context, message.src().and_then(|s| s.downcast_ref::<gst::Element>()))
            {
                element.set_context(context);
            }
        }
        gst::MessageView::HaveContext(have) => {
            let context = have.context();
            let kind = context.context_type();
            if SHARED_CONTEXT_TYPES.contains(&kind) && !shared.iter().any(|c| c.context_type() == kind) {
                shared.push(context);
            }
        }
        _ => {}
    }
}

/// Which decoders to use, from `LOOKOUT_HWDEC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderChoice {
    /// NVDEC if there is an NVIDIA GPU, else VA-API, else software.
    Auto,
    Nvdec,
    Va,
    Software,
}

impl DecoderChoice {
    /// `LOOKOUT_HWDEC`: unset or `auto`, `nvdec`, `va`, or `0`/`software`.
    pub fn from_env() -> Result<Self> {
        let value = std::env::var("LOOKOUT_HWDEC").unwrap_or_default();
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "1" => Ok(Self::Auto),
            "nvdec" | "nvidia" | "cuda" => Ok(Self::Nvdec),
            "va" | "vaapi" | "va-api" | "intel" | "amd" => Ok(Self::Va),
            "0" | "software" | "sw" | "off" | "none" => Ok(Self::Software),
            other => Err(anyhow!("LOOKOUT_HWDEC={other}: use auto, nvdec, va or software")),
        }
    }
}

/// The H.264/H.265 decoders of a hardware family, as registered on this machine.
/// The VA plugin names extra GPUs' decoders e.g. `varenderD129h264dec`.
fn hardware_decoders(plugin: &str) -> Vec<gst::PluginFeature> {
    gst::Registry::get()
        .features_by_plugin(plugin)
        .into_iter()
        .filter(|f| f.is::<gst::ElementFactory>())
        .filter(|f| f.name().ends_with("h264dec") || f.name().ends_with("h265dec"))
        .collect()
}

/// Rank the decoders so decodebin picks them in the order `choice` asks
/// for. Leaving it to GStreamer's own ranks is not enough: NVDEC and VA-API
/// both have rank primary + 1, and the tie goes to whichever sorts first.
pub fn choose_decoders(choice: DecoderChoice) {
    let (nvdec, va) = match choice {
        DecoderChoice::Auto => (gst::Rank::PRIMARY + 2, gst::Rank::PRIMARY + 1),
        DecoderChoice::Nvdec => (gst::Rank::PRIMARY + 2, gst::Rank::NONE),
        DecoderChoice::Va => (gst::Rank::NONE, gst::Rank::PRIMARY + 2),
        DecoderChoice::Software => (gst::Rank::NONE, gst::Rank::NONE),
    };
    for feature in hardware_decoders("nvcodec") {
        feature.set_rank(nvdec);
    }
    for feature in hardware_decoders("va") {
        feature.set_rank(va);
    }
    // The older gstreamer-vaapi plugin, if installed, must not win either.
    for feature in hardware_decoders("vaapi") {
        feature.set_rank(gst::Rank::NONE);
    }
}

/// What decodes a playing stream, for the status line and the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderInfo {
    /// GStreamer element factory, e.g. "vah264dec".
    pub element: String,
    /// How frames reach GTK: "GL", "DMABuf", "system memory", ...
    pub memory: String,
}

impl DecoderInfo {
    /// "NVDEC", "VA-API" or "software".
    pub fn kind(&self) -> &'static str {
        if self.element.starts_with("nv") {
            "NVDEC"
        } else if self.element.starts_with("va") {
            "VA-API"
        } else {
            "software"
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

        // videoconvert turns the decoders' NV12 into a format the sink takes
        // in system memory (without it, linking fails with "Noformat"), and
        // passes DMA-BUF frames the sink accepts through untouched.
        let sink = gst::Bin::new();
        let convert = gst::ElementFactory::make("videoconvert").build()?;
        sink.add_many([&convert, &gtksink])?;
        convert.link(&gtksink)?;
        let pad = convert.static_pad("sink").expect("videoconvert has a sink pad");
        sink.add_pad(&gst::GhostPad::with_target(&pad)?)?;

        let decodebin = gst::ElementFactory::make("uridecodebin3").property("uri", uri).build()?;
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
            share_context(message);
            gst::BusSyncReply::Pass
        });
        let watch = bus.add_watch_local(move |_, msg| {
            match msg.view() {
                gst::MessageView::Error(err) => {
                    let message = user_message(err);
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

impl Player {
    /// The video decoder in the pipeline and the memory its frames reach
    /// the sink in, once the stream is playing.
    pub fn decoder(&self) -> Option<DecoderInfo> {
        let decoder = self.pipeline.iterate_recurse().into_iter().flatten().find(|e| {
            e.factory().is_some_and(|f| {
                let klass = f.metadata(gst::ELEMENT_METADATA_KLASS).unwrap_or_default();
                klass.contains("Decoder") && klass.contains("Video")
            })
        })?;
        let element = decoder.factory()?.name().to_string();
        let sink = self
            .pipeline
            .iterate_recurse()
            .into_iter()
            .flatten()
            .find(|e| e.factory().is_some_and(|f| f.name() == "gtk4paintablesink"))?;
        let caps = sink.static_pad("sink")?.current_caps()?;
        let memory = match caps.features(0) {
            Some(f) if f.contains("memory:GLMemory") => "GL",
            Some(f) if f.contains("memory:DMABuf") => "DMABuf",
            Some(f) if f.contains("memory:VAMemory") => "VA memory",
            _ => "system memory",
        };
        Some(DecoderInfo { element, memory: memory.into() })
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
        let fakesink =
            gst::ElementFactory::make("fakesink").property("sync", false).property("async", false).build()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(value: &str) -> Result<DecoderChoice> {
        std::env::set_var("LOOKOUT_HWDEC", value);
        let result = DecoderChoice::from_env();
        std::env::remove_var("LOOKOUT_HWDEC");
        result
    }

    #[test]
    fn decoder_choice_from_env() {
        // One test, so no other test sees LOOKOUT_HWDEC half-set.
        assert_eq!(choice("").unwrap(), DecoderChoice::Auto);
        assert_eq!(choice("NVDEC").unwrap(), DecoderChoice::Nvdec);
        assert_eq!(choice("va").unwrap(), DecoderChoice::Va);
        assert_eq!(choice("vaapi").unwrap(), DecoderChoice::Va);
        assert_eq!(choice("0").unwrap(), DecoderChoice::Software, "the old way to turn it off");
        assert_eq!(choice("software").unwrap(), DecoderChoice::Software);
        assert!(choice("quicksync").is_err());
    }

    #[test]
    fn decoder_kinds() {
        let info = |element: &str| DecoderInfo { element: element.into(), memory: "system memory".into() };
        assert_eq!(info("nvh265dec").kind(), "NVDEC");
        assert_eq!(info("vah264dec").kind(), "VA-API");
        assert_eq!(info("varenderD129h264dec").kind(), "VA-API");
        assert_eq!(info("avdec_h264").kind(), "software");
    }

    #[test]
    fn software_choice_ranks_hardware_decoders_out() {
        gst::init().unwrap();
        choose_decoders(DecoderChoice::Software);
        for plugin in ["nvcodec", "va"] {
            for feature in hardware_decoders(plugin) {
                assert_eq!(feature.rank(), gst::Rank::NONE, "{}", feature.name());
            }
        }
        choose_decoders(DecoderChoice::Auto);
        for feature in hardware_decoders("nvcodec") {
            assert_eq!(feature.rank(), gst::Rank::PRIMARY + 2, "{}", feature.name());
        }
    }
}
