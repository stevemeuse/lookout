//! Listen and Talk in the status bar, for single-view cameras with audio.
//!
//! Listen plays the camera's microphone. Talk sends the computer's
//! microphone to the camera's speaker while held (cameras with an ONVIF
//! audio back-channel, such as the Reolink doorbell). The first press opens
//! a talk session to the camera, kept until the camera is left (see
//! `audio`). Listening is muted while talking: the doorbell's microphone
//! picks up its own speaker, so it would echo. The volume menu holds both
//! volumes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;

use crate::audio::{Format, StreamAudio, TalkError, TalkSession};
use crate::camera::Credentials;

/// Called with (listen volume, talk volume) when the user changed them.
pub type VolumesChanged = Box<dyn Fn(f64, f64)>;
/// Called with a message for the status line.
pub type Notify = Box<dyn Fn(&str)>;

/// Where to talk to: the camera's stream and its back-channel format.
pub struct TalkTarget {
    pub uri: String,
    pub credentials: Option<Credentials>,
    pub format: Format,
}

#[derive(Clone)]
pub struct AudioControls {
    inner: Rc<Inner>,
}

struct Inner {
    listen: gtk::ToggleButton,
    talk: gtk::Button,
    volumes: gtk::MenuButton,
    listen_volume: gtk::Scale,
    talk_volume: gtk::Scale,
    audio: RefCell<Option<Arc<StreamAudio>>>,
    target: RefCell<Option<TalkTarget>>,
    session: RefCell<Option<TalkSession>>,
    talking: Cell<bool>,
    /// Bumped by `detach`; errors from an earlier camera's session are ignored.
    generation: Cell<u64>,
    on_volumes: VolumesChanged,
    notify: Notify,
}

impl AudioControls {
    pub fn new(listen_volume: f64, talk_volume: f64, on_volumes: VolumesChanged, notify: Notify) -> Self {
        let listen = gtk::ToggleButton::builder()
            .label("Listen")
            .tooltip_text("Play the camera's microphone")
            .css_classes(["lookout-pill"])
            .visible(false)
            .build();
        let talk = gtk::Button::builder()
            .label("Talk")
            .tooltip_text("Hold to speak through the camera's speaker")
            .css_classes(["lookout-pill"])
            .visible(false)
            .build();
        let listen_volume = volume_scale(listen_volume);
        let talk_volume = volume_scale(talk_volume);
        let grid = gtk::Grid::builder().row_spacing(8).column_spacing(10).build();
        for (row, (label, scale)) in
            [("LISTEN", &listen_volume), ("TALK", &talk_volume)].into_iter().enumerate()
        {
            let label = gtk::Label::builder().label(label).xalign(0.0).css_classes(["lookout-label"]).build();
            grid.attach(&label, 0, row as i32, 1, 1);
            grid.attach(scale, 1, row as i32, 1, 1);
        }
        let popover = gtk::Popover::builder().child(&grid).css_classes(["lookout-canvas"]).build();
        let volumes = gtk::MenuButton::builder()
            .icon_name("audio-volume-high-symbolic")
            .tooltip_text("Listen and talk volume")
            .popover(&popover)
            .css_classes(["lookout-pill"])
            .visible(false)
            .build();

        let inner = Rc::new(Inner {
            listen,
            talk,
            volumes,
            listen_volume,
            talk_volume,
            audio: RefCell::default(),
            target: RefCell::default(),
            session: RefCell::default(),
            talking: Cell::new(false),
            generation: Cell::new(0),
            on_volumes,
            notify,
        });

        inner.listen.connect_toggled({
            let inner = Rc::downgrade(&inner);
            move |_| {
                if let Some(inner) = inner.upgrade() {
                    inner.apply_listening();
                }
            }
        });
        inner.listen_volume.connect_value_changed({
            let inner = Rc::downgrade(&inner);
            move |_| {
                if let Some(inner) = inner.upgrade() {
                    inner.apply_listening();
                }
            }
        });
        popover.connect_closed({
            let inner = Rc::downgrade(&inner);
            move |_| {
                if let Some(inner) = inner.upgrade() {
                    (inner.on_volumes)(inner.listen_level(), inner.talk_level());
                }
            }
        });

        // Push to talk: from press to release (or a cancelled press).
        let gesture = gtk::GestureClick::new();
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
        gesture.connect_pressed({
            let inner = Rc::downgrade(&inner);
            move |_, _, _, _| {
                if let Some(inner) = inner.upgrade() {
                    Inner::start_talking(&inner);
                }
            }
        });
        gesture.connect_end({
            let inner = Rc::downgrade(&inner);
            move |_, _| {
                if let Some(inner) = inner.upgrade() {
                    inner.stop_talking();
                }
            }
        });
        inner.talk.add_controller(gesture);
        Self { inner }
    }

    /// The status-bar widgets, in order.
    pub fn widgets(&self) -> [gtk::Widget; 3] {
        let i = &self.inner;
        [i.listen.clone().upcast(), i.talk.clone().upcast(), i.volumes.clone().upcast()]
    }

    /// Offer Listen if the playing stream has audio.
    pub fn offer_listening(&self, audio: Arc<StreamAudio>) {
        let i = &self.inner;
        i.listen.set_visible(audio.can_listen());
        *i.audio.borrow_mut() = Some(audio);
        i.update_volumes_button();
        i.apply_listening();
    }

    /// Offer Talk: the camera has a back-channel. `name` is for the log.
    pub fn offer_talking(&self, name: &str, target: TalkTarget) {
        eprintln!("lookout: {name}: two-way audio, the camera takes {}", target.format);
        let i = &self.inner;
        *i.target.borrow_mut() = Some(target);
        i.talk.set_visible(true);
        i.update_volumes_button();
    }

    /// The camera was left: stop talking, close the talk session, hide the
    /// controls. Listen keeps its state for the next camera.
    pub fn detach(&self) {
        let i = &self.inner;
        i.generation.set(i.generation.get() + 1);
        i.stop_talking();
        let session = i.session.borrow_mut().take();
        drop(session);
        i.audio.borrow_mut().take();
        i.target.borrow_mut().take();
        for widget in self.widgets() {
            widget.set_visible(false);
        }
    }
}

impl Inner {
    fn listen_level(&self) -> f64 {
        self.listen_volume.value() / 100.0
    }

    fn talk_level(&self) -> f64 {
        self.talk_volume.value() / 100.0
    }

    fn update_volumes_button(&self) {
        let talk = self.target.borrow().is_some();
        self.talk_volume.set_sensitive(talk);
        self.volumes.set_visible(self.listen.is_visible() || talk);
    }

    fn apply_listening(&self) {
        if let Some(audio) = self.audio.borrow().as_ref() {
            audio.set_listening(self.listen.is_active() && !self.talking.get(), self.listen_level());
        }
    }

    fn start_talking(inner: &Rc<Inner>) {
        if inner.talking.get() {
            return;
        }
        if inner.session.borrow().is_none() {
            let target = inner.target.borrow();
            let Some(target) = target.as_ref() else { return };
            let (weak, generation) = (Rc::downgrade(inner), inner.generation.get());
            let opened =
                TalkSession::open(&target.uri, target.credentials.as_ref(), target.format, move |error| {
                    if let Some(inner) = weak.upgrade().filter(|i| i.generation.get() == generation) {
                        inner.session_failed(&error);
                    }
                });
            match opened {
                Ok(session) => *inner.session.borrow_mut() = Some(session),
                Err(err) => return inner.report(&format!("Cannot talk: {err:#}")),
            }
        }
        let started = inner.session.borrow_mut().as_mut().map(|s| s.start_talking(inner.talk_level()));
        match started {
            Some(Ok(())) => {
                inner.talking.set(true);
                inner.talk.add_css_class("lookout-talking");
                inner.apply_listening();
            }
            Some(Err(err)) => inner.report(&format!("Cannot talk: {err:#}")),
            None => {}
        }
    }

    fn stop_talking(&self) {
        if !self.talking.replace(false) {
            return;
        }
        if let Some(session) = self.session.borrow_mut().as_mut() {
            session.stop_talking();
        }
        self.talk.remove_css_class("lookout-talking");
        self.apply_listening();
    }

    /// The talk session failed: drop it, so the next press tries again.
    fn session_failed(&self, error: &TalkError) {
        self.stop_talking();
        let session = self.session.borrow_mut().take();
        drop(session);
        self.report(&format!("Cannot talk: {error}"));
    }

    fn report(&self, message: &str) {
        eprintln!("lookout: {message}");
        (self.notify)(message);
    }
}

/// 0–200 %.
fn volume_scale(level: f64) -> gtk::Scale {
    let scale = gtk::Scale::builder()
        .orientation(gtk::Orientation::Horizontal)
        .width_request(200)
        .draw_value(true)
        .digits(0)
        .adjustment(&gtk::Adjustment::new((level * 100.0).clamp(0.0, 200.0), 0.0, 200.0, 5.0, 25.0, 0.0))
        .build();
    scale.add_mark(100.0, gtk::PositionType::Bottom, None);
    scale.set_format_value_func(|_, value| format!("{value:.0} %"));
    scale
}
