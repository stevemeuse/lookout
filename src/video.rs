//! GStreamer playback: RTSP in, hardware decode, GTK paintable out.
//!
//! Pipeline: uridecodebin3 (rtspsrc, depay, decoder) -> videoconvert -> gtk4paintablesink.
//! The decoder is NVDEC (nvh264dec/nvh265dec) on NVIDIA, VA-API (vah264dec/
//! vah265dec: Intel and AMD) otherwise, and software as the last resort (see
//! `choose_decoders`).
//!
//! How frames reach GTK (logged per stream, see `Player::decoder`):
//! - VA-API: through system memory by default. With `LOOKOUT_DMABUF=1`, as
//!   DMA-BUF (gst-plugin-gtk4's `dmabuf` feature) when GTK's display can import
//!   the decoder's layout (DRM modifier), i.e. when the same GPU decodes and
//!   drives the screen; but GTK 4.14 shows those NV12 frames red on Intel
//!   (see `gdk_debug`).
//! - NVDEC and software: system memory. Any GStreamer GL element (NVDEC's GL
//!   output, glupload, glcolorconvert, glsinkbin) needs a GL context shared
//!   with GTK's, and GStreamer 1.24 cannot share with GTK 4.14's config-less
//!   EGL context ("wrapped context could not retrieve config", EGL_BAD_CONTEXT).
//!   The sink would also take GL frames only as RGBA, while NVDEC gives NV12.
//!
//! All pipelines share one CUDA context and one VA display (see
//! `share_context`): with one CUDA context per pipeline, a 9-camera grid used
//! about 180 MB of GPU memory per camera.

use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use gst::prelude::*;
use gtk::{gdk, glib};

use crate::audio::StreamAudio;
use crate::camera::Credentials;

/// RTSP jitter buffer, in milliseconds. Low for live viewing on a LAN.
const RTSP_LATENCY_MS: u32 = 100;

/// Context types shared by all pipelines: the nvcodec elements' CUDA
/// context and the VA elements' display.
const SHARED_CONTEXT_TYPES: [&str; 2] = ["gst.cuda.context", "gst.va.display.handle"];

/// The first context of each shared type any pipeline created, handed to all later ones.
static SHARED_CONTEXTS: std::sync::Mutex<Vec<gst::Context>> = std::sync::Mutex::new(Vec::new());

/// `LOOKOUT_DMABUF`: `1` lets VA-API frames reach GTK as DMA-BUF; unset or
/// `0` (the default) copies them through system memory.
pub fn dmabuf_from_env() -> Result<bool> {
    let value = std::env::var("LOOKOUT_DMABUF").unwrap_or_default();
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Ok(true),
        "" | "0" | "off" | "no" | "false" => Ok(false),
        other => Err(anyhow!("LOOKOUT_DMABUF={other}: use 1 or 0")),
    }
}

/// The `GDK_DEBUG` value to start GTK with, from the user's (if any).
///
/// - `gl-prefer-gl` (desktop GL rather than GLES) only when the user set
///   nothing. It was meant for NVDEC's GL output, which GStreamer 1.24 cannot
///   share with GTK's EGL context anyway. GLX (`gl-glx`) crashes with the
///   NVIDIA driver, so stay on EGL.
/// - `dmabuf-disable` unless `dmabuf`, even when the user set other flags.
///   GTK 4.14 offers NV12 DMA-BUF whenever Vulkan can import it, but its GL
///   renderer then imports the frame as a GL_TEXTURE_2D and shows only the luma
///   plane: every tile red (Iris Xe, Mesa 25.2.8, 2026-12-20; EGL itself does
///   not list NV12). GTK's API does not say which renderer can import what,
///   so this cannot be detected. Copying through system memory cost 40 CPU-s
///   instead of 31 for a 6-camera grid over 4 minutes.
pub fn gdk_debug(user: Option<&str>, dmabuf: bool) -> String {
    let mut flags: Vec<&str> = match user {
        Some(value) => value.split([',', ' ', ':', ';']).filter(|f| !f.is_empty()).collect(),
        None => vec!["gl-prefer-gl"],
    };
    if !dmabuf && !flags.contains(&"dmabuf-disable") && !flags.contains(&"all") {
        flags.push("dmabuf-disable");
    }
    flags.join(",")
}

/// The shared contexts one pipeline uses, so they can be forgotten if it fails.
type UsedContexts = std::sync::Arc<std::sync::Mutex<Vec<gst::Context>>>;

/// Runs on GStreamer's streaming threads: answer decoders that ask for a
/// shared context type with the one already made, and remember the first
/// one of each type. Pipelines that start at the very same moment may still
/// each create one. `used` collects the contexts this pipeline got or made.
fn share_context(message: &gst::Message, used: &UsedContexts) {
    let mut shared = SHARED_CONTEXTS.lock().unwrap_or_else(|p| p.into_inner());
    let mut used = used.lock().unwrap_or_else(|p| p.into_inner());
    match message.view() {
        gst::MessageView::NeedContext(need) if SHARED_CONTEXT_TYPES.contains(&need.context_type()) => {
            let context = shared.iter().find(|c| c.context_type() == need.context_type());
            if let (Some(context), Some(element)) =
                (context, message.src().and_then(|s| s.downcast_ref::<gst::Element>()))
            {
                element.set_context(context);
                used.push(context.clone());
            }
        }
        gst::MessageView::HaveContext(have) => {
            let context = have.context();
            let kind = context.context_type();
            if SHARED_CONTEXT_TYPES.contains(&kind) {
                if !shared.iter().any(|c| c.context_type() == kind) {
                    shared.push(context.clone());
                }
                used.push(context);
            }
        }
        _ => {}
    }
}

/// After a pipeline failed in its decoder or stream (not the network or
/// login), stop handing out the shared contexts it used, so the next
/// pipelines make fresh ones. A GPU hang (i915 "GPU HANG ... Resetting vcs0")
/// leaves the VA display unusable: before this, every later stream sharing
/// it failed with not-negotiated until Lookout was restarted. Pipelines still
/// holding the old context keep it until they stop.
fn forget_shared_contexts(used: &UsedContexts) {
    let used = used.lock().unwrap_or_else(|p| p.into_inner());
    let mut shared = SHARED_CONTEXTS.lock().unwrap_or_else(|p| p.into_inner());
    let before = shared.len();
    shared.retain(|c| !used.iter().any(|u| u.as_ptr() == c.as_ptr()));
    if shared.len() < before {
        eprintln!("lookout: dropped the shared decoder context after a stream error; the next connection makes a new one");
    }
}

/// Which decoders to use for a codec (see `DecoderChoices`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderChoice {
    /// NVDEC if there is an NVIDIA GPU, else VA-API, else software.
    Auto,
    Nvdec,
    Va,
    Software,
}

impl DecoderChoice {
    fn parse(variable: &str, value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "1" => Ok(Self::Auto),
            "nvdec" | "nvidia" | "cuda" => Ok(Self::Nvdec),
            "va" | "vaapi" | "va-api" | "intel" | "amd" => Ok(Self::Va),
            "0" | "software" | "sw" | "off" | "none" => Ok(Self::Software),
            other => Err(anyhow!("{variable}={other}: use auto, nvdec, va or software")),
        }
    }
}

/// The codecs Lookout picks a decoder for, as in the decoders' names.
pub const CODECS: [&str; 2] = ["h264", "h265"];

/// Which decoders to use for each codec: `LOOKOUT_HWDEC` for all, and
/// `LOOKOUT_HWDEC_H264` / `LOOKOUT_HWDEC_H265` to override it for one.
/// Intel's media driver 24.1 hangs the GPU's video engine on Reolink's
/// H.265 main streams (Iris Xe, 2026-12-20; with and without DMA-BUF, so the
/// decoder itself; driver 26.4.3 fixes it), so `LOOKOUT_HWDEC_H265=software`
/// keeps VA-API for the H.264 substreams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderChoices {
    pub h264: DecoderChoice,
    pub h265: DecoderChoice,
}

impl DecoderChoices {
    pub fn from_env() -> Result<Self> {
        let read = |variable: &str| std::env::var(variable).ok().filter(|v| !v.trim().is_empty());
        let all = match read("LOOKOUT_HWDEC") {
            Some(value) => DecoderChoice::parse("LOOKOUT_HWDEC", &value)?,
            None => DecoderChoice::Auto,
        };
        let codec = |variable: &str| match read(variable) {
            Some(value) => DecoderChoice::parse(variable, &value),
            None => Ok(all),
        };
        Ok(Self { h264: codec("LOOKOUT_HWDEC_H264")?, h265: codec("LOOKOUT_HWDEC_H265")? })
    }

    fn for_codec(&self, codec: &str) -> DecoderChoice {
        if codec == "h265" {
            self.h265
        } else {
            self.h264
        }
    }
}

/// The `codec` decoders of a hardware family, as registered on this machine.
/// The VA plugin names extra GPUs' decoders e.g. `varenderD129h264dec`.
fn hardware_decoders(plugin: &str, codec: &str) -> Vec<gst::PluginFeature> {
    let suffix = format!("{codec}dec");
    gst::Registry::get()
        .features_by_plugin(plugin)
        .into_iter()
        .filter(|f| f.is::<gst::ElementFactory>())
        .filter(|f| f.name().ends_with(&suffix))
        .collect()
}

/// Rank the decoders so decodebin picks them in the order `choices` asks
/// for. Leaving it to GStreamer's own ranks is not enough: NVDEC and VA-API
/// both have rank primary + 1, and the tie goes to whichever sorts first.
pub fn choose_decoders(choices: DecoderChoices) {
    for codec in CODECS {
        let (nvdec, va) = match choices.for_codec(codec) {
            DecoderChoice::Auto => (gst::Rank::PRIMARY + 2, gst::Rank::PRIMARY + 1),
            DecoderChoice::Nvdec => (gst::Rank::PRIMARY + 2, gst::Rank::NONE),
            DecoderChoice::Va => (gst::Rank::NONE, gst::Rank::PRIMARY + 2),
            DecoderChoice::Software => (gst::Rank::NONE, gst::Rank::NONE),
        };
        for feature in hardware_decoders("nvcodec", codec) {
            feature.set_rank(nvdec);
        }
        for feature in hardware_decoders("va", codec) {
            feature.set_rank(va);
        }
        // The older gstreamer-vaapi plugin, if installed, must not win either.
        for feature in hardware_decoders("vaapi", codec) {
            feature.set_rank(gst::Rank::NONE);
        }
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
    /// The video sink, for snapshots of the last frame.
    sink: gst::Element,
    /// Listening to the camera (single view only).
    pub audio: Option<Arc<StreamAudio>>,
    bus_watch: Option<gst::bus::BusWatchGuard>,
    used_contexts: UsedContexts,
}

impl Player {
    /// The frame on screen, at the stream's full resolution.
    pub fn last_frame(&self) -> Option<gst::Sample> {
        self.sink.property::<Option<gst::Sample>>("last-sample")
    }

    /// `with_audio`: offer the camera's microphone for listening (single
    /// view). Without, audio is discarded. Talking uses its own session
    /// (see `audio`).
    pub fn new(uri: &str, credentials: Option<Credentials>, with_audio: bool) -> Result<Self> {
        let audio = with_audio.then(|| Arc::new(StreamAudio::default()));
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
        let pad_audio = audio.clone();
        decodebin.connect_pad_added(move |_, pad| {
            let (Some(sink), Some(pipeline)) = (sink_weak.upgrade(), pipeline_weak.upgrade()) else { return };
            let media = |prefix: &str| {
                pad.current_caps()
                    .or_else(|| Some(pad.query_caps(None)))
                    .and_then(|caps| caps.structure(0).map(|s| s.name().starts_with(prefix)))
                    .unwrap_or(false)
                    || pad.name().starts_with(prefix.trim_end_matches('/'))
            };
            let is_video = media("video/");
            if !is_video && media("audio/") {
                if let Some(audio) = &pad_audio {
                    if audio.add_listener(&pipeline, pad) {
                        return;
                    }
                }
            }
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

        Ok(Self {
            pipeline,
            paintable,
            sink: gtksink,
            audio,
            bus_watch: None,
            used_contexts: Default::default(),
        })
    }

    /// Start playing. `on_error` is called on the GTK main thread with a
    /// message suitable for showing to the user, on an error or when the
    /// stream ends.
    pub fn play(&mut self, on_error: impl Fn(String) + 'static) -> Result<()> {
        let bus = self.pipeline.bus().ok_or_else(|| anyhow!("pipeline has no bus"))?;
        let used = self.used_contexts.clone();
        bus.set_sync_handler(move |_, message| {
            share_context(message, &used);
            gst::BusSyncReply::Pass
        });
        let used = self.used_contexts.clone();
        let watch = bus.add_watch_local(move |_, msg| {
            match msg.view() {
                gst::MessageView::Error(err) => {
                    let message = user_message(err);
                    eprintln!("lookout: {message} ({:?})", err.debug());
                    // Network and login failures say nothing about the GPU.
                    if !err.error().is::<gst::ResourceError>() {
                        forget_shared_contexts(&used);
                    }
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

/// Latency, TCP and login for an rtspsrc (other sources are left alone).
pub(crate) fn configure_rtsp_source(source: &gst::Element, credentials: Option<&Credentials>) {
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

/// Encode a frame as PNG (blocking: call it off the UI thread).
pub fn encode_png(frame: &gst::Sample) -> Result<Vec<u8>> {
    let png = gst_video::convert_sample(
        frame,
        &gst::Caps::new_empty_simple("image/png"),
        gst::ClockTime::from_seconds(10),
    )
    .context("could not convert the frame to PNG")?;
    let buffer = png.buffer().context("the PNG has no data")?;
    let map = buffer.map_readable().context("could not read the PNG")?;
    Ok(map.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(vars: &[(&str, &str)]) -> Result<DecoderChoices> {
        const ALL: [&str; 3] = ["LOOKOUT_HWDEC", "LOOKOUT_HWDEC_H264", "LOOKOUT_HWDEC_H265"];
        for (name, value) in vars {
            std::env::set_var(name, value);
        }
        let result = DecoderChoices::from_env();
        for name in ALL {
            std::env::remove_var(name);
        }
        result
    }

    fn choice(value: &str) -> Result<DecoderChoice> {
        let result = choices(&[("LOOKOUT_HWDEC", value)])?;
        assert_eq!(result.h264, result.h265, "LOOKOUT_HWDEC alone sets both codecs");
        Ok(result.h264)
    }

    #[test]
    fn decoder_choice_from_env() {
        // One test, so no other test sees LOOKOUT_HWDEC* half-set.
        use DecoderChoice::*;
        assert_eq!(choice("").unwrap(), Auto);
        assert_eq!(choice("NVDEC").unwrap(), Nvdec);
        assert_eq!(choice("va").unwrap(), Va);
        assert_eq!(choice("vaapi").unwrap(), Va);
        assert_eq!(choice("0").unwrap(), Software, "the old way to turn it off");
        assert_eq!(choice("software").unwrap(), Software);
        assert!(choice("quicksync").is_err());

        let both = |h264, h265| DecoderChoices { h264, h265 };
        assert_eq!(choices(&[("LOOKOUT_HWDEC_H265", "software")]).unwrap(), both(Auto, Software));
        assert_eq!(
            choices(&[("LOOKOUT_HWDEC", "va"), ("LOOKOUT_HWDEC_H265", "sw")]).unwrap(),
            both(Va, Software)
        );
        assert_eq!(
            choices(&[("LOOKOUT_HWDEC", "0"), ("LOOKOUT_HWDEC_H264", "va")]).unwrap(),
            both(Va, Software)
        );
        assert_eq!(choices(&[("LOOKOUT_HWDEC", "va"), ("LOOKOUT_HWDEC_H264", " ")]).unwrap(), both(Va, Va));
        let err = choices(&[("LOOKOUT_HWDEC_H265", "qsv")]).unwrap_err();
        assert!(err.to_string().starts_with("LOOKOUT_HWDEC_H265=qsv"), "{err}");
    }

    #[test]
    fn failed_pipeline_contexts_are_no_longer_shared() {
        gst::init().unwrap();
        let shared = || SHARED_CONTEXTS.lock().unwrap().iter().map(|c| c.as_ptr()).collect::<Vec<_>>();
        let have = |context: &gst::Context| gst::message::HaveContext::new(context.clone());
        let (first_used, second_used) = (UsedContexts::default(), UsedContexts::default());

        // The first pipeline makes the VA display; the second is handed it.
        let display = gst::Context::new("gst.va.display.handle", true);
        share_context(&have(&display), &first_used);
        assert!(shared().contains(&display.as_ptr()));
        let decoder = gst::ElementFactory::make("fakesink").build().unwrap();
        let need = gst::message::NeedContext::builder("gst.va.display.handle").src(&decoder).build();
        share_context(&need, &second_used);
        assert_eq!(second_used.lock().unwrap().len(), 1, "the second pipeline used the shared display");

        // Other context types are not shared.
        share_context(&have(&gst::Context::new("gst.gl.app_context", true)), &first_used);
        assert_eq!(first_used.lock().unwrap().len(), 1);

        // After the second one fails, the next pipeline's display is shared instead.
        forget_shared_contexts(&second_used);
        assert!(!shared().contains(&display.as_ptr()));
        let fresh = gst::Context::new("gst.va.display.handle", true);
        share_context(&have(&fresh), &UsedContexts::default());
        assert!(shared().contains(&fresh.as_ptr()));
        // A pipeline that still held the old display forgets nothing new.
        forget_shared_contexts(&first_used);
        assert!(shared().contains(&fresh.as_ptr()));
        SHARED_CONTEXTS.lock().unwrap().clear();
    }

    #[test]
    fn gdk_debug_turns_dmabuf_off_unless_asked() {
        assert_eq!(gdk_debug(None, false), "gl-prefer-gl,dmabuf-disable");
        assert_eq!(gdk_debug(None, true), "gl-prefer-gl");
        // The user's flags are kept; DMA-BUF stays off unless asked for.
        assert_eq!(gdk_debug(Some("opengl"), false), "opengl,dmabuf-disable");
        assert_eq!(gdk_debug(Some("opengl,dmabuf"), true), "opengl,dmabuf");
        assert_eq!(gdk_debug(Some("gl-prefer-gl,dmabuf-disable"), false), "gl-prefer-gl,dmabuf-disable");
        assert_eq!(gdk_debug(Some("gl-prefer-gl,dmabuf-disable"), true), "gl-prefer-gl,dmabuf-disable");
        assert_eq!(gdk_debug(Some(""), false), "dmabuf-disable");
    }

    #[test]
    fn dmabuf_from_env_parses() {
        let read = |value: &str| {
            std::env::set_var("LOOKOUT_DMABUF", value);
            let result = dmabuf_from_env();
            std::env::remove_var("LOOKOUT_DMABUF");
            result
        };
        assert!(!read("").unwrap());
        assert!(!read("0").unwrap());
        assert!(read("1").unwrap());
        assert!(read("On").unwrap());
        assert!(read("maybe").is_err());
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
        use DecoderChoice::*;
        gst::init().unwrap();
        choose_decoders(DecoderChoices { h264: Software, h265: Software });
        for plugin in ["nvcodec", "va"] {
            for codec in CODECS {
                for feature in hardware_decoders(plugin, codec) {
                    assert_eq!(feature.rank(), gst::Rank::NONE, "{}", feature.name());
                }
            }
        }
        // Per codec: VA for H.264, software for H.265.
        choose_decoders(DecoderChoices { h264: Va, h265: Software });
        for feature in hardware_decoders("va", "h264") {
            assert_eq!(feature.rank(), gst::Rank::PRIMARY + 2, "{}", feature.name());
        }
        for feature in hardware_decoders("va", "h265") {
            assert_eq!(feature.rank(), gst::Rank::NONE, "{}", feature.name());
        }
        choose_decoders(DecoderChoices { h264: Auto, h265: Auto });
        for codec in CODECS {
            for feature in hardware_decoders("nvcodec", codec) {
                assert_eq!(feature.rank(), gst::Rank::PRIMARY + 2, "{}", feature.name());
            }
        }
    }
}
