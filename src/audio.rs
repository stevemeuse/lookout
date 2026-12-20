//! Camera audio in single view: listening to the camera's microphone and
//! talking through its speaker.
//!
//! Listening: the stream's audio track (decoded by uridecodebin3) plays
//! through a volume element that stays muted until the user listens.
//!
//! Talking: the ONVIF audio back-channel. A camera that has one offers an
//! extra `a=sendonly` audio track when asked with
//! `Require: www.onvif.org/ver20/backchannel` (the Reolink doorbell:
//! PCMU/8000). The video stream never asks for it, because the doorbell has
//! a single back-channel and keeps it about 25 s after a session ends,
//! refusing the next SETUP that wants it with "453 Not Enough Bandwidth":
//! video that asked for it would fail on a quick return to the camera, and
//! would hold the camera's only talk channel while nobody talks.
//! Instead `probe_backchannel` reads the stream description (no SETUP, so
//! nothing is held), and the first Talk press opens a `TalkSession`: a
//! second RTSP session with only the back-channel selected, kept until the
//! user leaves the camera. While Talk is held, a `Talk` pipeline turns the
//! microphone into RTP packets in the camera's format and pushes them into
//! that session. The microphone is open only while talking.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use gst::prelude::*;
use gtk::glib;

use crate::camera::Credentials;

/// Audio formats Lookout can send.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Encoding {
    /// G.711 µ-law
    Pcmu,
    /// G.711 A-law
    Pcma,
}

impl Encoding {
    fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_uppercase().as_str() {
            "PCMU" => Some(Self::Pcmu),
            "PCMA" => Some(Self::Pcma),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Pcmu => "PCMU",
            Self::Pcma => "PCMA",
        }
    }

    fn elements(self) -> (&'static str, &'static str) {
        match self {
            Self::Pcmu => ("mulawenc", "rtppcmupay"),
            Self::Pcma => ("alawenc", "rtppcmapay"),
        }
    }
}

/// What the camera's back-channel takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Format {
    pub encoding: Encoding,
    pub rate: i32,
    pub payload: u32,
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.encoding.name(), self.rate)
    }
}

/// The back-channel described by a track rtspsrc offers: `Ok(None)` for an
/// ordinary track, `Err` for a back-channel in a format Lookout cannot send.
fn parse_backchannel(caps: &gst::CapsRef) -> Result<Option<Format>> {
    let Some(s) = caps.structure(0) else { return Ok(None) };
    if !s.has_field("a-sendonly") {
        return Ok(None);
    }
    let name = s.get::<&str>("encoding-name").unwrap_or("?");
    let encoding = Encoding::from_name(name)
        .ok_or_else(|| anyhow!("the camera takes {name}, which Lookout cannot send"))?;
    let rate = s.get::<i32>("clock-rate").unwrap_or(8000);
    let payload = s.get::<i32>("payload").map(|p| p as u32).unwrap_or(match encoding {
        Encoding::Pcmu => 0,
        Encoding::Pcma => 8,
    });
    Ok(Some(Format { encoding, rate, payload }))
}

/// An rtspsrc for `uri` that asks for the back-channel; `select` decides
/// which offered tracks are set up.
fn backchannel_source(
    uri: &str,
    credentials: Option<&Credentials>,
    select: impl Fn(u32, &gst::Caps) -> bool + Send + Sync + 'static,
) -> Result<gst::Element> {
    let source = gst::ElementFactory::make("rtspsrc").property("location", uri).build()?;
    crate::video::configure_rtsp_source(&source, credentials);
    source.set_property_from_str("backchannel", "onvif");
    source.connect("select-stream", false, move |args| {
        let stream = args[1].get::<u32>().unwrap_or_default();
        let selected = args[2].get::<gst::Caps>().map(|caps| select(stream, &caps)).unwrap_or(false);
        Some(selected.to_value())
    });
    Ok(source)
}

/// Whether the camera at `uri` has a back-channel Lookout can talk into:
/// `Ok(None)` if its stream description has none, `Err` if the description
/// could not be read. Reads the description only: nothing is set up, so
/// nothing is held.
pub async fn probe_backchannel(uri: &str, credentials: Option<Credentials>) -> Result<Option<Format>> {
    let found = Arc::new(Mutex::new(None));
    // Whether rtspsrc got as far as offering tracks.
    let described = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let failure = Rc::new(RefCell::new(None::<String>));
    let (done, finished) = async_channel::bounded::<()>(1);
    let pipeline = gst::Pipeline::new();
    let source = {
        let (found, described) = (found.clone(), described.clone());
        backchannel_source(uri, credentials.as_ref(), move |_, caps| {
            described.store(true, Ordering::Relaxed);
            match parse_backchannel(caps) {
                Ok(Some(format)) => *found.lock().unwrap() = Some(format),
                Ok(None) => {}
                Err(err) => eprintln!("lookout: no talking: {err:#}"),
            }
            false // Set nothing up.
        })?
    };
    pipeline.add(&source)?;
    // Selecting nothing ends in "No supported stream was found" once the
    // description is read: that error is the probe's normal end.
    let bus = pipeline.bus().context("no bus")?;
    let watch = bus.add_watch_local({
        let (done, failure) = (done.clone(), failure.clone());
        move |_, message| {
            match message.view() {
                gst::MessageView::Error(err) => {
                    failure.borrow_mut().get_or_insert_with(|| err.error().to_string());
                    let _ = done.try_send(());
                }
                gst::MessageView::Eos(_) => {
                    let _ = done.try_send(());
                }
                _ => {}
            }
            glib::ControlFlow::Continue
        }
    })?;
    // If it fires after the probe ended, it sends to nobody: harmless.
    glib::timeout_add_local_once(Duration::from_secs(10), move || {
        let _ = done.try_send(());
    });
    pipeline.set_state(gst::State::Playing)?;
    let _ = finished.recv().await;
    drop(watch);
    let _ = pipeline.set_state(gst::State::Null);
    if !described.load(Ordering::Relaxed) {
        let reason = failure.borrow_mut().take().unwrap_or_else(|| "no answer in 10 s".into());
        return Err(anyhow!(reason));
    }
    let format = *found.lock().unwrap();
    Ok(format)
}

/// What a single-view stream offers to listen to. Filled in from a
/// GStreamer streaming thread while the stream starts; read from the UI.
#[derive(Default)]
pub struct StreamAudio {
    listen: Mutex<Option<gst::Element>>,
}

impl StreamAudio {
    /// Play the camera's decoded audio `pad`, muted until `set_listening`.
    /// Returns false if it could not be set up (the caller discards the pad).
    pub(crate) fn add_listener(&self, pipeline: &gst::Pipeline, pad: &gst::Pad) -> bool {
        if self.listen.lock().unwrap().is_some() {
            return false;
        }
        let result = (|| -> Result<gst::Element> {
            let bin = gst::parse::bin_from_description(
                "queue max-size-time=1000000000 leaky=downstream ! audioconvert ! audioresample \
                 ! volume name=listen mute=true ! autoaudiosink",
                true,
            )?;
            let volume = bin.by_name("listen").context("no volume element")?;
            pipeline.add(&bin)?;
            pad.link(&bin.static_pad("sink").context("no sink pad")?)?;
            bin.sync_state_with_parent()?;
            Ok(volume)
        })();
        match result {
            Ok(volume) => {
                *self.listen.lock().unwrap() = Some(volume);
                true
            }
            Err(err) => {
                eprintln!("lookout: cannot play the camera's audio: {err:#}");
                false
            }
        }
    }

    pub fn can_listen(&self) -> bool {
        self.listen.lock().unwrap().is_some()
    }

    /// Unmute (`on`) or mute the camera's audio; `volume` 1.0 is unchanged.
    pub fn set_listening(&self, on: bool, volume: f64) {
        if let Some(element) = self.listen.lock().unwrap().as_ref() {
            element.set_property("volume", volume.clamp(0.0, 4.0));
            element.set_property("mute", !on);
        }
    }
}

/// Why a talk session ended.
#[derive(Debug, Clone, PartialEq)]
pub enum TalkError {
    /// 453: another client has the camera's back-channel, or a session
    /// that ended less than about half a minute ago still does.
    Busy,
    Other(String),
}

impl std::fmt::Display for TalkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str(
                "the camera's talk channel is in use (by another app, or a session that ended \
                 less than half a minute ago)",
            ),
            Self::Other(message) => f.write_str(message),
        }
    }
}

/// An RTSP session to the camera with only its back-channel set up.
pub struct TalkSession {
    pipeline: gst::Pipeline,
    source: gst::Element,
    /// The back-channel's stream number, once rtspsrc offered it.
    stream: Arc<Mutex<Option<u32>>>,
    format: Format,
    _watch: gst::bus::BusWatchGuard,
    talking: Option<Talk>,
}

impl TalkSession {
    /// Connect; `on_error` is called (on the GTK main thread) if the session
    /// fails, after which it sends nothing.
    pub fn open(
        uri: &str,
        credentials: Option<&Credentials>,
        format: Format,
        on_error: impl Fn(TalkError) + 'static,
    ) -> Result<Self> {
        let stream = Arc::new(Mutex::new(None));
        let source = {
            let stream = stream.clone();
            backchannel_source(uri, credentials, move |number, caps| {
                let is_backchannel = matches!(parse_backchannel(caps), Ok(Some(_)));
                if is_backchannel {
                    *stream.lock().unwrap() = Some(number);
                }
                is_backchannel
            })?
        };
        let pipeline = gst::Pipeline::new();
        pipeline.add(&source)?;
        let watch = pipeline.bus().context("no bus")?.add_watch_local(move |_, message| {
            if let gst::MessageView::Error(err) = message.view() {
                let debug = err.debug().map(|d| d.to_string()).unwrap_or_default();
                let error = if debug.contains("(453)") || debug.contains("Not Enough Bandwidth") {
                    TalkError::Busy
                } else {
                    TalkError::Other(err.error().to_string())
                };
                eprintln!("lookout: talk session: {error} ({debug})");
                on_error(error);
            }
            glib::ControlFlow::Continue
        })?;
        pipeline.set_state(gst::State::Playing)?;
        Ok(Self { pipeline, source, stream, format, _watch: watch, talking: None })
    }

    /// Open the microphone and send it; `volume` 1.0 is unchanged.
    pub fn start_talking(&mut self, volume: f64) -> Result<()> {
        if self.talking.is_none() {
            self.talking =
                Some(Talk::start("autoaudiosrc", self.format, &self.source, &self.stream, volume)?);
        }
        Ok(())
    }

    pub fn stop_talking(&mut self) {
        self.talking.take();
    }
}

impl Drop for TalkSession {
    fn drop(&mut self) {
        self.talking.take();
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// The microphone, sent into a talk session while this lives.
struct Talk {
    pipeline: gst::Pipeline,
    started: Instant,
    /// Packets the session took, and their total audio duration (ns).
    packets: Arc<AtomicU64>,
    sent_ns: Arc<AtomicU64>,
}

impl Talk {
    fn start(
        microphone: &str,
        format: Format,
        session: &gst::Element,
        stream: &Arc<Mutex<Option<u32>>>,
        volume: f64,
    ) -> Result<Self> {
        let description = talk_pipeline(microphone, format, volume);
        let pipeline = gst::parse::launch(&description)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("talk pipeline is not a pipeline"))?;
        let appsink = pipeline
            .by_name("out")
            .context("no appsink")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| anyhow!("out is not an appsink"))?;
        let (target, stream) = (session.downgrade(), stream.clone());
        let (packets, sent_ns) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (count, total) = (packets.clone(), sent_ns.clone());
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let source = target.upgrade().ok_or(gst::FlowError::Flushing)?;
                    // Until the session has the back-channel, the
                    // microphone's first moments are dropped.
                    let Some(stream) = *stream.lock().unwrap() else { return Ok(gst::FlowSuccess::Ok) };
                    let pushed = source
                        .emit_by_name::<gst::FlowReturn>("push-backchannel-sample", &[&stream, &sample]);
                    // A refused packet (the session is still connecting) is
                    // just lost: keep talking.
                    if pushed == gst::FlowReturn::Ok {
                        count.fetch_add(1, Ordering::Relaxed);
                        if let Some(d) = sample.buffer().and_then(|b| b.duration()) {
                            total.fetch_add(d.nseconds(), Ordering::Relaxed);
                        }
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        pipeline.set_state(gst::State::Playing).context("cannot open the microphone")?;
        Ok(Self { pipeline, started: Instant::now(), packets, sent_ns })
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        eprintln!(
            "lookout: talked for {:.1} s: {} packets, {:.1} s of audio sent",
            self.started.elapsed().as_secs_f64(),
            self.packets.load(Ordering::Relaxed),
            self.sent_ns.load(Ordering::Relaxed) as f64 / 1e9,
        );
    }
}

/// Microphone (`source`) to RTP packets in the camera's format, ending in
/// an appsink named "out".
fn talk_pipeline(source: &str, format: Format, volume: f64) -> String {
    let (encoder, payloader) = format.encoding.elements();
    // 20 ms packets, the usual size for G.711.
    format!(
        "{source} ! audioconvert ! audioresample \
         ! audio/x-raw,format=S16LE,channels=1,rate={rate} ! volume volume={volume} \
         ! {encoder} ! {payloader} pt={payload} min-ptime=20000000 max-ptime=20000000 \
         ! appsink name=out sync=false max-buffers=50 drop=true",
        rate = format.rate,
        payload = format.payload,
        volume = volume.clamp(0.0, 4.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(text: &str) -> gst::Caps {
        gst::init().unwrap();
        text.parse().unwrap()
    }

    #[test]
    fn finds_the_doorbells_backchannel() {
        // What rtspsrc gives for the Reolink doorbell's track3.
        let c = caps(
            "application/x-rtp, media=audio, payload=0, clock-rate=8000, encoding-name=PCMU, a-sendonly=(string)\"\"",
        );
        let format = parse_backchannel(&c).unwrap().unwrap();
        assert_eq!(format, Format { encoding: Encoding::Pcmu, rate: 8000, payload: 0 });
        assert_eq!(format.to_string(), "PCMU/8000");
    }

    #[test]
    fn ignores_ordinary_tracks_and_refuses_unknown_formats() {
        let video = caps("application/x-rtp, media=video, payload=96, clock-rate=90000, encoding-name=H265");
        assert_eq!(parse_backchannel(&video).unwrap(), None);
        let aac = caps(
            "application/x-rtp, media=audio, payload=97, clock-rate=16000, encoding-name=MPEG4-GENERIC, a-sendonly=(string)\"\"",
        );
        assert!(parse_backchannel(&aac).is_err());
    }

    #[test]
    fn talk_pipeline_makes_packets_in_the_cameras_format() {
        gst::init().unwrap();
        for (encoding, name, payload) in [(Encoding::Pcmu, "PCMU", 0), (Encoding::Pcma, "PCMA", 8)] {
            let format = Format { encoding, rate: 8000, payload };
            let description = talk_pipeline("audiotestsrc num-buffers=10", format, 0.5);
            let test = gst::parse::launch(&description).unwrap().downcast::<gst::Pipeline>().unwrap();
            let sink = test.by_name("out").unwrap().downcast::<gst_app::AppSink>().unwrap();
            test.set_state(gst::State::Playing).unwrap();
            let sample = sink.pull_sample().expect("a packet");
            let s = sample.caps().unwrap().structure(0).unwrap().to_owned();
            assert_eq!(s.get::<&str>("encoding-name").unwrap(), name);
            assert_eq!(s.get::<i32>("payload").unwrap(), payload as i32);
            assert_eq!(s.get::<i32>("clock-rate").unwrap(), 8000);
            // 20 ms of 8 kHz G.711 is 160 bytes, after a 12-byte RTP header.
            assert_eq!(sample.buffer().unwrap().size(), 12 + 160);
            test.set_state(gst::State::Null).unwrap();
        }
    }
}
