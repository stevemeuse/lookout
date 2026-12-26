//! The pan/tilt/zoom/focus panel over the single view, for cameras that
//! have those controls (the E1 Zoom, the OMVI 3i's pan/tilt lens). Arrows and −/+ act while held;
//! sliders go to a position. Cameras without controls are remembered for
//! the session, so the panel does not try them again.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use crate::camera::{Credentials, SavedCamera};
use crate::ptz::{self, Abilities, Command, Direction, Extras, Position, Preset, Update};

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
    presets_row: gtk::Box,
    /// One pill per saved preset.
    preset_buttons: gtk::FlowBox,
    add_preset: gtk::MenuButton,
    presets: RefCell<Vec<Preset>>,
    /// Auto-track, Patrol and Guard.
    switches_row: gtk::Box,
    tracking: gtk::ToggleButton,
    patrol: gtk::ToggleButton,
    guard: gtk::MenuButton,
    guard_go: gtk::Button,
    guard_return: gtk::CheckButton,
    light_row: gtk::Box,
    light: gtk::ToggleButton,
    brightness: gtk::Scale,
    message: gtk::Label,
    commands: RefCell<Option<async_channel::Sender<Command>>>,
    /// Bumped on every connect; updates from an older camera are ignored.
    generation: Cell<u64>,
    /// Set while the code (not the user) moves sliders or switches.
    updating: Cell<bool>,
    /// Cameras (id and lens) found to have no controls, this session.
    without_controls: RefCell<HashSet<(String, usize)>>,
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

        let move_pad =
            gtk::Grid::builder().row_spacing(4).column_spacing(4).valign(gtk::Align::Center).build();
        let zoom = slider();
        let focus = slider();
        let (zoom_row, zoom_steps) = slider_row("ZOOM", &zoom, "list-remove-symbolic", "list-add-symbolic");
        let (focus_row, focus_steps) =
            slider_row("FOCUS", &focus, "list-remove-symbolic", "list-add-symbolic");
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
        let (presets_row, preset_buttons, add_preset, preset_name) = presets_row();
        sliders.append(&zoom_row);
        sliders.append(&focus_row);
        sliders.append(&presets_row);

        let tracking = pill_toggle("Auto-track", "Follow people, vehicles and animals by itself");
        let patrol = pill_toggle("Patrol", "Go round the presets, staying 10 seconds at each");
        let guard_save = gtk::Button::builder().label("Save the current view as guard position").build();
        let guard_go = gtk::Button::builder().label("Go there now").build();
        let guard_return = gtk::CheckButton::new();
        let guard_menu = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
        guard_menu.append(&guard_save);
        guard_menu.append(&guard_go);
        guard_menu.append(&guard_return);
        let guard_popover = gtk::Popover::builder().child(&guard_menu).build();
        let guard = gtk::MenuButton::builder()
            .label("Guard")
            .tooltip_text("The view the camera goes back to after being moved")
            .popover(&guard_popover)
            .css_classes(["lookout-pill"])
            .build();
        for button in [&guard_save, &guard_go] {
            button.add_css_class("flat");
        }
        let switches_row = labelled_row("AUTO");
        switches_row.append(&tracking);
        switches_row.append(&patrol);
        switches_row.append(&guard);
        let light = pill_toggle("Spotlight", "Turn the camera's white light on");
        light.set_valign(gtk::Align::Center);
        let brightness = slider();
        brightness.set_hexpand(true);
        brightness.set_tooltip_text(Some("Spotlight brightness"));
        let light_row = labelled_row("LIGHT");
        light_row.append(&light);
        light_row.append(&brightness);
        sliders.append(&switches_row);
        sliders.append(&light_row);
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
            presets_row,
            preset_buttons,
            add_preset,
            presets: RefCell::default(),
            switches_row,
            tracking,
            patrol,
            guard,
            guard_go,
            guard_return,
            light_row,
            light,
            brightness,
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
        connect_add_preset(&inner, &preset_name);
        connect_slider(&inner, &inner.zoom, Command::ZoomTo);
        connect_slider(&inner, &inner.focus, Command::FocusTo);
        connect_slider(&inner, &inner.brightness, Command::SpotlightBrightness);
        connect_switch(&inner, &inner.tracking, Command::Track);
        connect_switch(&inner, &inner.patrol, Command::Patrol);
        connect_switch(&inner, &inner.light, Command::Spotlight);
        inner.guard_return.connect_toggled({
            let inner = Rc::downgrade(&inner);
            move |check| {
                if let Some(inner) = inner.upgrade().filter(|i| !i.updating.get()) {
                    inner.send(Command::GuardReturn(check.is_active()));
                }
            }
        });
        for (button, command) in [(&guard_save, Command::SetGuard), (&inner.guard_go, Command::GoToGuard)] {
            let (inner, popover) = (Rc::downgrade(&inner), guard_popover.clone());
            button.connect_clicked(move |_| {
                popover.popdown();
                if let Some(inner) = inner.upgrade() {
                    inner.send(command.clone());
                }
            });
        }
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
        let key = (camera.id.clone(), camera.lens);
        if camera.rtsp_url.is_some() || self.inner.without_controls.borrow().contains(&key) {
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
                    Update::Ready { abilities, position, presets, extras, fingerprint } => {
                        if let Some(fingerprint) = fingerprint {
                            (inner.on_fingerprint)(&id, fingerprint);
                        }
                        inner.show(&abilities, &position);
                        Inner::set_presets(&inner, presets);
                        inner.set_extras(&extras);
                    }
                    Update::Extras(extras) => inner.set_extras(&extras),
                    Update::Position(position) => inner.set_position(&position),
                    Update::Presets(presets) => Inner::set_presets(&inner, presets),
                    Update::Unavailable(reason) => {
                        eprintln!("lookout: {name}: no camera controls ({reason})");
                        inner.without_controls.borrow_mut().insert(key.clone());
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
        inner.presets.borrow_mut().clear();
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
        self.presets_row.set_visible(abilities.presets);
        if let Some((min, max)) = abilities.spotlight {
            self.brightness.set_range(min as f64, max as f64);
        }
        self.updating.set(false);
        self.set_position(position);
        self.message.set_visible(false);
        self.toggle.set_visible(true);
        self.widget.set_visible(self.toggle.is_active());
    }

    /// One pill per preset: click to go there; right-click to save the
    /// current view over it or delete it.
    fn set_presets(inner: &Rc<Inner>, presets: Vec<Preset>) {
        while let Some(child) = inner.preset_buttons.first_child() {
            inner.preset_buttons.remove(&child);
        }
        for preset in &presets {
            let button = gtk::Button::builder()
                .label(&preset.name)
                .tooltip_text("Go to this view. Right-click: save the current view here, or delete.")
                .css_classes(["lookout-pill"])
                .build();
            let weak = Rc::downgrade(inner);
            let id = preset.id;
            button.connect_clicked(move |_| {
                if let Some(inner) = weak.upgrade() {
                    inner.send(Command::GoToPreset(id));
                }
            });
            preset_menu(inner, &button, preset);
            inner.preset_buttons.insert(&button, -1);
        }
        let full = ptz::free_slot(&presets).is_none();
        inner.add_preset.set_sensitive(!full);
        inner.add_preset.set_tooltip_text(Some(if full {
            "All 64 preset slots are in use"
        } else {
            "Save the current view as a preset"
        }));
        *inner.presets.borrow_mut() = presets;
    }

    fn set_extras(&self, extras: &Extras) {
        self.updating.set(true);
        self.tracking.set_visible(extras.tracking.is_some());
        self.tracking.set_active(extras.tracking == Some(true));
        self.patrol.set_visible(extras.patrol.is_some());
        self.patrol.set_active(extras.patrol == Some(true));
        self.guard.set_visible(extras.guard.is_some());
        if let Some(guard) = &extras.guard {
            self.guard_go.set_sensitive(guard.set);
            self.guard_return.set_sensitive(guard.set);
            self.guard_return.set_active(guard.enabled);
            self.guard_return
                .set_label(Some(&format!("Go back there {} seconds after being moved", guard.timeout)));
        }
        self.switches_row
            .set_visible(extras.tracking.is_some() || extras.patrol.is_some() || extras.guard.is_some());
        self.light_row.set_visible(extras.spotlight.is_some());
        if let Some(light) = &extras.spotlight {
            self.light.set_active(light.on);
            self.brightness.set_value(light.brightness as f64);
        }
        self.updating.set(false);
    }

    fn set_position(&self, position: &Position) {
        self.updating.set(true);
        if let Some(zoom) = position.zoom {
            self.zoom.set_value(zoom as f64);
        }
        if let Some(focus) = position.focus {
            self.focus.set_value(focus as f64);
        }
        self.updating.set(false);
    }
}

/// LABEL, for a row of pills under the sliders.
fn labelled_row(label: &str) -> gtk::Box {
    let row = gtk::Box::builder().spacing(6).visible(false).build();
    row.append(
        &gtk::Label::builder().label(label).width_chars(6).xalign(0.0).css_classes(["lookout-label"]).build(),
    );
    row
}

fn pill_toggle(label: &str, tooltip: &str) -> gtk::ToggleButton {
    gtk::ToggleButton::builder().label(label).tooltip_text(tooltip).css_classes(["lookout-pill"]).build()
}

/// Send `command` when the user (not the code) flips `button`.
fn connect_switch(inner: &Rc<Inner>, button: &gtk::ToggleButton, command: fn(bool) -> Command) {
    let weak = Rc::downgrade(inner);
    button.connect_toggled(move |button| {
        if let Some(inner) = weak.upgrade().filter(|i| !i.updating.get()) {
            inner.send(command(button.is_active()));
        }
    });
}

/// PRESETS  [Door] [Bench] … [+]
fn presets_row() -> (gtk::Box, gtk::FlowBox, gtk::MenuButton, gtk::Entry) {
    let row = gtk::Box::builder().spacing(6).build();
    row.append(
        &gtk::Label::builder()
            .label("PRESETS")
            .width_chars(6)
            .xalign(0.0)
            .valign(gtk::Align::Start)
            .margin_top(6)
            .css_classes(["lookout-label"])
            .build(),
    );
    let buttons = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(5)
        .column_spacing(4)
        .row_spacing(4)
        .hexpand(true)
        .build();
    row.append(&buttons);

    let name = gtk::Entry::builder()
        .placeholder_text("Name")
        .max_length(ptz::PRESET_NAME_MAX as i32)
        .activates_default(true)
        .build();
    let save = gtk::Button::builder().label("Save").css_classes(["lookout-pill"]).build();
    let form = gtk::Box::builder().spacing(6).build();
    form.append(&name);
    form.append(&save);
    let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    column.append(&gtk::Label::builder().label("Save the current view as").xalign(0.0).build());
    column.append(&form);
    let popover = gtk::Popover::builder().child(&column).build();
    popover.set_default_widget(Some(&save));
    let add = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .popover(&popover)
        .valign(gtk::Align::Start)
        .css_classes(["lookout-pill"])
        .build();
    // Save and Enter both submit; the handler is on the entry's "activate".
    save.connect_clicked({
        let name = name.clone();
        move |_| name.emit_activate()
    });
    popover.connect_show({
        let name = name.clone();
        move |_| {
            name.set_text("");
            name.grab_focus();
        }
    });
    row.append(&add);
    (row, buttons, add, name)
}

fn connect_add_preset(inner: &Rc<Inner>, name: &gtk::Entry) {
    let weak = Rc::downgrade(inner);
    name.connect_activate(move |entry| {
        let Some(inner) = weak.upgrade() else { return };
        let text = entry.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        let presets = inner.presets.borrow().clone();
        // Same name: replace that preset rather than adding a twin.
        let id = presets.iter().find(|p| p.name == text).map(|p| p.id).or_else(|| ptz::free_slot(&presets));
        if let Some(id) = id {
            inner.send(Command::SavePreset { id, name: text });
        }
        inner.add_preset.popdown();
    });
}

/// Right-click menu on a preset pill.
fn preset_menu(inner: &Rc<Inner>, button: &gtk::Button, preset: &Preset) {
    let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
    let popover = gtk::Popover::builder().child(&column).build();
    popover.set_parent(button);
    // The popover is a child of the button: drop it with the button.
    button.connect_destroy({
        let popover = popover.clone();
        move |_| popover.unparent()
    });
    for (label, command) in [
        ("Save the current view here", Command::SavePreset { id: preset.id, name: preset.name.clone() }),
        ("Delete", Command::DeletePreset(preset.id)),
    ] {
        let item = gtk::Button::builder().label(label).css_classes(["flat"]).build();
        let (weak, popover) = (Rc::downgrade(inner), popover.clone());
        item.connect_clicked(move |_| {
            popover.popdown();
            if let Some(inner) = weak.upgrade() {
                inner.send(command.clone());
            }
        });
        column.append(&item);
    }
    let right_click = gtk::GestureClick::builder().button(3).build();
    right_click.connect_pressed(move |_, _, _, _| popover.popup());
    button.add_controller(right_click);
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
        &gtk::Label::builder().label(label).width_chars(6).xalign(0.0).css_classes(["lookout-label"]).build(),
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
            inner.send(command.clone());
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
