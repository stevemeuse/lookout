//! The pan/tilt/zoom/focus panel over the single view, for cameras that
//! have those controls (the E1 Zoom). Arrows and −/+ act while held;
//! sliders go to a position. Cameras without controls are remembered for
//! the session, so the panel does not try them again.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::glib;

use crate::camera::{Credentials, SavedCamera};
use crate::ptz::{self, Abilities, Command, Direction, Position, Update};

/// Wait this long after a slider stops moving before sending the position.
const SLIDER_DELAY: Duration = Duration::from_millis(250);

/// Called with the camera id and its certificate fingerprint, the first
/// time it is seen.
pub type FingerprintCallback = Rc<dyn Fn(&str, String)>;

pub struct PtzPanel {
    /// Goes in an overlay over the video.
    pub widget: gtk::Box,
    inner: Rc<Inner>,
}

struct Inner {
    widget: gtk::Box,
    /// The status-bar pill that shows or hides the panel.
    toggle: gtk::ToggleButton,
    move_pad: gtk::Grid,
    zoom_row: gtk::Box,
    zoom: gtk::Scale,
    focus_row: gtk::Box,
    focus: gtk::Scale,
    focus_steps: [gtk::Button; 2],
    autofocus: gtk::ToggleButton,
    message: gtk::Label,
    commands: RefCell<Option<async_channel::Sender<Command>>>,
    /// Bumped on every connect; updates from an older camera are ignored.
    generation: Cell<u64>,
    /// Set while the code (not the user) moves sliders or switches.
    updating: Cell<bool>,
    /// Cameras found to have no controls (by id), this session.
    without_controls: RefCell<HashSet<String>>,
    pending_slider: RefCell<Option<glib::SourceId>>,
    on_fingerprint: FingerprintCallback,
}

impl PtzPanel {
    pub fn new(toggle: &gtk::ToggleButton, on_fingerprint: FingerprintCallback) -> Self {
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(16)
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .margin_end(12)
            .margin_bottom(12)
            .css_classes(["lookout-panel", "lookout-ptz"])
            .visible(false)
            .build();

        let move_pad = gtk::Grid::builder().row_spacing(4).column_spacing(4).valign(gtk::Align::Center).build();
        let zoom = slider();
        let focus = slider();
        let (zoom_row, zoom_steps) = slider_row("ZOOM", &zoom, "list-remove-symbolic", "list-add-symbolic");
        let (focus_row, focus_steps) = slider_row("FOCUS", &focus, "list-remove-symbolic", "list-add-symbolic");
        let autofocus = gtk::ToggleButton::builder()
            .label("Auto")
            .tooltip_text("Autofocus. Off: focus by hand with the slider or − and +.")
            .css_classes(["lookout-pill"])
            .build();
        focus_row.append(&autofocus);
        let message = gtk::Label::builder()
            .css_classes(["lookout-bad", "caption"])
            .wrap(true)
            .max_width_chars(40)
            .xalign(0.0)
            .visible(false)
            .build();
        let sliders = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        sliders.append(&zoom_row);
        sliders.append(&focus_row);
        sliders.append(&message);
        widget.append(&move_pad);
        widget.append(&sliders);

        let inner = Rc::new(Inner {
            widget: widget.clone(),
            toggle: toggle.clone(),
            move_pad,
            zoom_row,
            zoom,
            focus_row,
            focus,
            focus_steps: focus_steps.clone(),
            autofocus,
            message,
            commands: RefCell::default(),
            generation: Cell::new(0),
            updating: Cell::new(false),
            without_controls: RefCell::default(),
            pending_slider: RefCell::default(),
            on_fingerprint,
        });

        for (icon, tip, direction, column, row) in [
            ("go-up-symbolic", "Tilt up", Direction::Up, 1, 0),
            ("go-previous-symbolic", "Pan left", Direction::Left, 0, 1),
            ("go-next-symbolic", "Pan right", Direction::Right, 2, 1),
            ("go-down-symbolic", "Tilt down", Direction::Down, 1, 2),
        ] {
            let button = pill_icon(icon, &format!("{tip} (hold)"));
            hold(&button, &inner, Command::Move(direction));
            inner.move_pad.attach(&button, column, row, 1, 1);
        }
        hold(&zoom_steps[0], &inner, Command::ZoomOut);
        hold(&zoom_steps[1], &inner, Command::ZoomIn);
        hold(&focus_steps[0], &inner, Command::FocusNear);
        hold(&focus_steps[1], &inner, Command::FocusFar);
        connect_slider(&inner, &inner.zoom, Command::ZoomTo);
        connect_slider(&inner, &inner.focus, Command::FocusTo);
        inner.autofocus.connect_toggled({
            let inner = Rc::downgrade(&inner);
            move |button| {
                let Some(inner) = inner.upgrade() else { return };
                if !inner.updating.get() {
                    inner.send(Command::SetAutofocus(button.is_active()));
                    inner.set_manual_focus(!button.is_active());
                }
            }
        });
        toggle.connect_toggled({
            let inner = Rc::downgrade(&inner);
            move |toggle| {
                if let Some(inner) = inner.upgrade() {
                    inner.widget.set_visible(toggle.is_active() && inner.commands.borrow().is_some());
                }
            }
        });
        toggle.set_visible(false);
        Self { widget, inner }
    }

    /// Show the controls for `camera`, if it has any.
    pub fn connect(&self, camera: &SavedCamera, credentials: Credentials) {
        self.disconnect();
        if camera.rtsp_url.is_some() || self.inner.without_controls.borrow().contains(&camera.id) {
            return;
        }
        let generation = self.inner.generation.get();
        let (commands, updates) = ptz::start(camera.clone(), credentials);
        *self.inner.commands.borrow_mut() = Some(commands);
        let inner = Rc::downgrade(&self.inner);
        let (id, name) = (camera.id.clone(), camera.name.clone());
        glib::spawn_future_local(async move {
            while let Ok(update) = updates.recv().await {
                let Some(inner) = inner.upgrade() else { break };
                if inner.generation.get() != generation {
                    break;
                }
                match update {
                    Update::Ready { abilities, position, fingerprint } => {
                        if let Some(fingerprint) = fingerprint {
                            (inner.on_fingerprint)(&id, fingerprint);
                        }
                        inner.show(&abilities, &position);
                    }
                    Update::Position(position) => inner.set_position(&position),
                    Update::Unavailable(reason) => {
                        eprintln!("lookout: {name}: no camera controls ({reason})");
                        inner.without_controls.borrow_mut().insert(id.clone());
                        inner.commands.borrow_mut().take();
                        break;
                    }
                    Update::Failed(problem) => {
                        eprintln!("lookout: {name}: camera control failed: {problem}");
                        inner.message.set_label(&format!("Not done: {problem}"));
                        inner.message.set_visible(true);
                    }
                }
            }
        });
    }

    /// Hide the panel and let the worker log out.
    pub fn disconnect(&self) {
        let inner = &self.inner;
        inner.generation.set(inner.generation.get() + 1);
        inner.commands.borrow_mut().take();
        if let Some(source) = inner.pending_slider.borrow_mut().take() {
            source.remove();
        }
        inner.widget.set_visible(false);
        inner.toggle.set_visible(false);
    }
}

impl Inner {
    fn send(&self, command: Command) {
        self.message.set_visible(false);
        if let Some(commands) = self.commands.borrow().as_ref() {
            let _ = commands.send_blocking(command);
        }
    }

    fn show(&self, abilities: &Abilities, position: &Position) {
        self.updating.set(true);
        self.move_pad.set_visible(abilities.pan_tilt);
        self.zoom_row.set_visible(abilities.zoom.is_some());
        if let Some((min, max)) = abilities.zoom {
            self.zoom.set_range(min as f64, max as f64);
        }
        self.focus_row.set_visible(abilities.focus.is_some());
        if let Some((min, max)) = abilities.focus {
            self.focus.set_range(min as f64, max as f64);
        }
        self.autofocus.set_visible(abilities.autofocus_switch);
        self.updating.set(false);
        self.set_position(position);
        if !abilities.autofocus_switch {
            self.set_manual_focus(true);
        }
        self.message.set_visible(false);
        self.toggle.set_visible(true);
        self.widget.set_visible(self.toggle.is_active());
    }

    fn set_position(&self, position: &Position) {
        self.updating.set(true);
        if let Some(zoom) = position.zoom {
            self.zoom.set_value(zoom as f64);
        }
        if let Some(focus) = position.focus {
            self.focus.set_value(focus as f64);
        }
        if let Some(autofocus) = position.autofocus {
            self.autofocus.set_active(autofocus);
            self.set_manual_focus(!autofocus);
        }
        self.updating.set(false);
    }

    /// Manual focus controls work only with autofocus off.
    fn set_manual_focus(&self, manual: bool) {
        self.focus.set_sensitive(manual);
        for button in &self.focus_steps {
            button.set_sensitive(manual);
        }
    }
}

fn slider() -> gtk::Scale {
    gtk::Scale::builder()
        .orientation(gtk::Orientation::Horizontal)
        .width_request(180)
        .draw_value(true)
        .digits(0)
        .adjustment(&gtk::Adjustment::new(0.0, 0.0, 1.0, 1.0, 1.0, 0.0))
        .build()
}

/// LABEL  [−] ——slider—— [+]
fn slider_row(label: &str, scale: &gtk::Scale, minus: &str, plus: &str) -> (gtk::Box, [gtk::Button; 2]) {
    let row = gtk::Box::builder().spacing(6).build();
    row.append(
        &gtk::Label::builder()
            .label(label)
            .width_chars(6)
            .xalign(0.0)
            .css_classes(["lookout-label"])
            .build(),
    );
    let steps = [pill_icon(minus, "Hold to step down"), pill_icon(plus, "Hold to step up")];
    row.append(&steps[0]);
    row.append(scale);
    row.append(&steps[1]);
    (row, steps)
}

fn pill_icon(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .css_classes(["lookout-pill"])
        .valign(gtk::Align::Center)
        .build()
}

/// While `button` is held: `command`; on release: Stop.
fn hold(button: &gtk::Button, inner: &Rc<Inner>, command: Command) {
    let gesture = gtk::GestureClick::new();
    // Before the button's own handling, which would swallow the press.
    gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(inner);
    gesture.connect_pressed(move |_, _, _, _| {
        if let Some(inner) = weak.upgrade() {
            inner.send(command);
        }
    });
    let weak = Rc::downgrade(inner);
    // `end` comes on release and when the press is cancelled (focus lost...).
    gesture.connect_end(move |_, _| {
        if let Some(inner) = weak.upgrade() {
            inner.send(Command::Stop);
        }
    });
    button.add_controller(gesture);
}

/// Send the slider's position once the user stops moving it.
fn connect_slider(inner: &Rc<Inner>, scale: &gtk::Scale, command: fn(i64) -> Command) {
    let weak = Rc::downgrade(inner);
    scale.connect_value_changed(move |scale| {
        let Some(inner) = weak.upgrade() else { return };
        if inner.updating.get() {
            return;
        }
        if let Some(source) = inner.pending_slider.borrow_mut().take() {
            source.remove();
        }
        let value = scale.value().round() as i64;
        let weak = Rc::downgrade(&inner);
        let source = glib::timeout_add_local_once(SLIDER_DELAY, move || {
            if let Some(inner) = weak.upgrade() {
                inner.pending_slider.borrow_mut().take();
                inner.send(command(value));
            }
        });
        *inner.pending_slider.borrow_mut() = Some(source);
    });
}
