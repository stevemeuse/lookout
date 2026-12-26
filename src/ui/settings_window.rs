//! Camera settings window for Reolink cameras (web API over HTTPS).
//!
//! Built from what each camera reports: every control comes from a setting
//! present in both the camera's current values and its allowed ranges
//! (`action: 1`), so models with fewer options simply show fewer controls.
//! Apply sends only the sections that changed.

use std::cell::RefCell;
use std::rc::Rc;

use anyhow::Result;
use gtk::prelude::*;
use gtk::{gio, glib};
use serde_json::{json, Value};

use crate::camera::{Credentials, SavedCamera};
use crate::https::CertificateChanged;
use crate::onvif::NotAuthorized;
use crate::onvif_imaging::{self, Imaging, IrCut};
use crate::reolink_api::{Reply, Session};
use crate::secrets;

/// `on_applied`: called after changes were saved on the camera.
type OnApplied = Rc<dyn Fn(&str, Applied)>;
/// Callbacks run when the value at a JSON pointer changes.
type Listeners = Rc<RefCell<Vec<(String, Box<dyn Fn()>)>>>;
/// A stream field: JSON key, label and how to show its value.
type Field = (&'static str, &'static str, fn(&Value) -> String);

/// One Get/Set command pair, e.g. GetImage/SetImage with key "Image".
struct SectionDef {
    get: &'static str,
    set: &'static str,
    key: &'static str,
}

const SECTIONS: [SectionDef; 5] = [
    SectionDef { get: "GetImage", set: "SetImage", key: "Image" },
    SectionDef { get: "GetIsp", set: "SetIsp", key: "Isp" },
    SectionDef { get: "GetIrLights", set: "SetIrLights", key: "IrLights" },
    SectionDef { get: "GetEnc", set: "SetEnc", key: "Enc" },
    SectionDef { get: "GetOsd", set: "SetOsd", key: "Osd" },
];

/// A loaded section: the camera's values, the user's edits, allowed values.
struct Section {
    def: &'static SectionDef,
    /// The camera's values: updated after each successful Apply.
    original: RefCell<Value>,
    edited: Rc<RefCell<Value>>,
    range: Value,
}

impl Section {
    fn changed(&self) -> bool {
        *self.edited.borrow() != *self.original.borrow()
    }
}

/// What the window reports back after a successful Apply.
pub struct Applied {
    /// The encoding changed: the camera restarted its streams.
    pub encoding_changed: bool,
}

/// Open the settings window. `on_fingerprint` is called the first time a
/// camera's certificate is seen; `on_applied` after changes were saved.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    camera: SavedCamera,
    on_fingerprint: impl Fn(&str, String) + 'static,
    on_applied: impl Fn(&str, Applied) + 'static,
) {
    let window = gtk::Window::builder()
        .title(format!("{} settings", camera.name))
        .transient_for(parent)
        .modal(true)
        .default_width(560)
        .default_height(620)
        .build();
    let stack = gtk::Stack::new();
    window.set_child(Some(&stack));
    stack.add_named(&centered_message("Reading the camera's settings…", true), Some("loading"));
    window.present();

    let camera_for_load = camera.clone();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || load(&camera_for_load)).await;
        let (sections, fingerprint) = match result {
            Ok(Ok(Loaded::Reolink(sections, fingerprint))) => (sections, fingerprint),
            Ok(Ok(Loaded::Onvif(imaging))) => {
                let page = build_onvif_page(&window, camera, imaging, Rc::new(on_applied));
                stack.add_named(&page, Some("settings"));
                stack.set_visible_child_name("settings");
                return;
            }
            Ok(Err(err)) => {
                eprintln!("lookout: {}: reading settings failed: {err:#}", camera.name);
                stack.add_named(&centered_message(&explain(&err), false), Some("error"));
                stack.set_visible_child_name("error");
                return;
            }
            Err(_) => return,
        };
        if camera.tls_fingerprint.is_none() {
            on_fingerprint(&camera.id, fingerprint.clone());
        }
        let camera = SavedCamera { tls_fingerprint: Some(fingerprint), ..camera };
        let page = build_page(&window, camera, sections, Rc::new(on_applied));
        stack.add_named(&page, Some("settings"));
        stack.set_visible_child_name("settings");
    });
}

enum Loaded {
    /// Reolink's web API: its sections, and the certificate's fingerprint.
    Reolink(Vec<(&'static SectionDef, Reply)>, String),
    /// No Reolink web API (the doorbell, other brands): ONVIF imaging.
    Onvif(Imaging),
}

/// Off the main thread: Reolink's web API if the camera has it, else the
/// ONVIF imaging settings.
fn load(camera: &SavedCamera) -> Result<Loaded> {
    match load_reolink(camera) {
        Ok((sections, fingerprint)) => Ok(Loaded::Reolink(sections, fingerprint)),
        Err(err) if no_reolink_api(&err) => {
            eprintln!("lookout: {}: no Reolink web API ({err:#}); using ONVIF imaging", camera.name);
            let credentials = credentials(camera)?;
            onvif_imaging::Target::connect(&camera.onvif_url(), &credentials)
                .and_then(|target| target.read())
                .map(Loaded::Onvif)
                .map_err(|onvif_err| {
                    onvif_err.context(format!("no Reolink web API ({err:#}), and ONVIF imaging failed"))
                })
        }
        Err(err) => Err(err),
    }
}

/// The camera does not speak Reolink's web API (nothing on port 443, or
/// something else there). A refused login or a changed certificate is not
/// that: those are shown, never worked around.
fn no_reolink_api(err: &anyhow::Error) -> bool {
    if err.chain().any(|e| e.is::<CertificateChanged>() || e.is::<NotAuthorized>()) {
        return false;
    }
    let text = format!("{err:#}");
    [
        "could not connect",
        "TLS handshake",
        "reading the camera's reply",
        "incomplete HTTP reply",
        "bad HTTP status line",
        "not JSON",
    ]
    .iter()
    .any(|sign| text.contains(sign))
}

/// Off the main thread: log in, read every section with its range.
fn load_reolink(camera: &SavedCamera) -> Result<(Vec<(&'static SectionDef, Reply)>, String)> {
    let credentials = credentials(camera)?;
    let session = Session::login(&camera.host, &credentials, camera.tls_fingerprint.as_deref())?;
    let mut sections = Vec::new();
    for def in &SECTIONS {
        // Not every model has every section (e.g. no IR lights).
        match session.get(def.get, json!({"channel": camera.lens}), true) {
            Ok(mut reply) => {
                if let Some(range) = reply.range.as_mut() {
                    keep_lens_encodings(range, camera.lens);
                }
                sections.push((def, reply));
            }
            Err(err) => eprintln!("lookout: {}: {} not available: {err:#}", camera.name, def.get),
        }
    }
    let fingerprint = session.fingerprint().to_string();
    session.logout()?;
    Ok((sections, fingerprint))
}

/// Off the main thread: log in and send each changed section.
fn apply(camera: &SavedCamera, changes: Vec<(&'static str, Value)>) -> Result<()> {
    let credentials = credentials(camera)?;
    let session = Session::login(&camera.host, &credentials, camera.tls_fingerprint.as_deref())?;
    for (set, param) in changes {
        session.set(set, param)?;
    }
    session.logout()
}

fn credentials(camera: &SavedCamera) -> Result<Credentials> {
    let password = secrets::lookup(&camera.id)?
        .ok_or_else(|| anyhow::anyhow!("no password is saved for this camera"))?;
    Ok(Credentials { username: camera.username.clone(), password })
}

fn explain(err: &anyhow::Error) -> String {
    let text = format!("{err:#}");
    if text.contains("could not connect") {
        format!(
            "Could not reach the camera's web API (HTTPS, port 443).\n\n\
             Some cameras (e.g. the Reolink doorbell) ship with it turned off; \
             it is under Network → Advanced → Server Settings in the Reolink app.\n\n{text}"
        )
    } else if text.contains("not JSON")
        || text.contains("TLS handshake")
        || text.contains("reading the camera's reply")
    {
        format!(
            "This camera does not seem to offer Reolink's web API, so its settings \
             cannot be changed here yet.\n\n{text}"
        )
    } else {
        text
    }
}

fn centered_message(text: &str, busy: bool) -> gtk::Box {
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .valign(gtk::Align::Center)
        .margin_start(24)
        .margin_end(24)
        .build();
    if busy {
        let spinner = gtk::Spinner::new();
        spinner.start();
        column.append(&spinner);
    }
    column.append(
        &gtk::Label::builder()
            .label(text)
            .wrap(true)
            .justify(gtk::Justification::Center)
            .selectable(!busy)
            .build(),
    );
    column
}

// ---- The settings page ----

fn build_page(
    window: &gtk::Window,
    camera: SavedCamera,
    loaded: Vec<(&'static SectionDef, Reply)>,
    on_applied: OnApplied,
) -> gtk::Box {
    let sections: Vec<Section> = loaded
        .into_iter()
        .filter_map(|(def, reply)| {
            let original = reply.value.get(def.key)?.clone();
            let range = reply.range.as_ref().and_then(|r| r.get(def.key)).cloned().unwrap_or(Value::Null);
            Some(Section {
                def,
                edited: Rc::new(RefCell::new(original.clone())),
                original: RefCell::new(original),
                range,
            })
        })
        .collect();
    let section = |key: &str| sections.iter().find(|s| s.def.key == key);

    let notebook = gtk::Notebook::new();
    if let Some(image) = section("Image") {
        let form = Form::new();
        for (pointer, label) in [
            ("/bright", "Brightness"),
            ("/contrast", "Contrast"),
            ("/saturation", "Saturation"),
            ("/sharpen", "Sharpness"),
            ("/hue", "Hue"),
        ] {
            form.add_auto(image, pointer, label);
        }
        notebook.append_page(&form.widget(), Some(&gtk::Label::new(Some("Image"))));
    }

    let day_night = Form::new();
    if let Some(isp) = section("Isp") {
        day_night.add_auto(isp, "/dayNight", "Day/night mode");
        day_night.add_auto(isp, "/dayNightThreshold", "Switch threshold");
    }
    if let Some(ir) = section("IrLights") {
        day_night.add_auto(ir, "/state", "Infrared lights");
    }
    if let Some(isp) = section("Isp") {
        day_night.add_auto(isp, "/antiFlicker", "Anti-flicker");
        day_night.add_auto(isp, "/exposure", "Exposure");
        day_night.add_auto(isp, "/backLight", "Backlight");
        day_night.add_auto(isp, "/mirroring", "Mirror image");
        day_night.add_auto(isp, "/rotation", "Flip image");
    }
    if !day_night.is_empty() {
        notebook.append_page(&day_night.widget(), Some(&gtk::Label::new(Some("Day & night"))));
    }

    if let Some(enc) = section("Enc") {
        let form = Form::new();
        form.add_note("Changing these restarts the camera's video streams.");
        add_encoding(&form, enc, "mainStream", "Main stream");
        add_encoding(&form, enc, "subStream", "Substream");
        notebook.append_page(&form.widget(), Some(&gtk::Label::new(Some("Encoding"))));
    }

    if let Some(osd) = section("Osd") {
        let form = Form::new();
        form.add_auto(osd, "/osdChannel/name", "Name shown on video");
        form.add_auto(osd, "/osdChannel/enable", "Show name");
        form.add_auto(osd, "/osdChannel/pos", "Name position");
        form.add_auto(osd, "/osdTime/enable", "Show date and time");
        form.add_auto(osd, "/osdTime/pos", "Date and time position");
        form.add_auto(osd, "/watermark", "Reolink watermark");
        notebook.append_page(&form.widget(), Some(&gtk::Label::new(Some("On-screen text"))));
    }

    let (buttons, status, apply_button) = button_row(window);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.append(&notebook);
    page.append(&buttons);
    notebook.set_vexpand(true);

    let sections = Rc::new(sections);
    apply_button.connect_clicked(move |button| {
        let changes: Vec<(&'static str, Value)> = sections
            .iter()
            .filter(|s| s.changed())
            .map(|s| (s.def.set, set_param(s.def.key, &s.edited.borrow(), camera.lens)))
            .collect();
        if changes.is_empty() {
            status.set_label("Nothing changed.");
            return;
        }
        let encoding_changed = changes.iter().any(|(set, _)| *set == "SetEnc");
        button.set_sensitive(false);
        status.set_label("Saving…");
        let (camera, button, status, sections, on_applied) =
            (camera.clone(), button.clone(), status.clone(), sections.clone(), on_applied.clone());
        glib::spawn_future_local(async move {
            let for_thread = camera.clone();
            let result = gio::spawn_blocking(move || apply(&for_thread, changes)).await;
            button.set_sensitive(true);
            match result {
                Ok(Ok(())) => {
                    status.set_label("Saved.");
                    // The edits are now the camera's values.
                    for section in sections.iter() {
                        *section.original.borrow_mut() = section.edited.borrow().clone();
                    }
                    on_applied(&camera.id, Applied { encoding_changed });
                }
                Ok(Err(err)) => {
                    eprintln!("lookout: {}: saving settings failed: {err:#}", camera.name);
                    status.set_label(&format!("Not saved: {err:#}"));
                }
                Err(_) => status.set_label("Saving crashed."),
            }
        });
    });
    page
}

// ---- The ONVIF page (image settings only) ----

fn build_onvif_page(
    window: &gtk::Window,
    camera: SavedCamera,
    imaging: Imaging,
    on_applied: OnApplied,
) -> gtk::Box {
    let original = Rc::new(RefCell::new(imaging.clone()));
    let edited = Rc::new(RefCell::new(imaging));
    let form = Form::new();
    form.add_note(
        "This camera has no Reolink web API, so only the image settings it offers over ONVIF are shown here.",
    );

    let level_count = edited.borrow().levels.len();
    for index in 0..level_count {
        let level = edited.borrow().levels[index].clone();
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, level.min, level.max, 1.0);
        scale.set_value(level.value);
        scale.set_draw_value(true);
        scale.set_digits(0);
        let edited = edited.clone();
        scale.connect_value_changed(move |s| edited.borrow_mut().levels[index].value = s.value().round());
        form.add_row(level.label, &scale);
    }
    let ir_modes = edited.borrow().ir_cut.as_ref().map(|c| (c.modes.clone(), c.mode.clone()));
    if let Some((modes, mode)) = ir_modes {
        let labels: Vec<String> = modes.iter().map(|m| IrCut::label(m)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let dropdown = gtk::DropDown::from_strings(&labels);
        dropdown.set_selected(modes.iter().position(|m| *m == mode).unwrap_or(0) as u32);
        let edited = edited.clone();
        dropdown.connect_selected_notify(move |d| {
            if let (Some(mode), Some(ir)) =
                (modes.get(d.selected() as usize), edited.borrow_mut().ir_cut.as_mut())
            {
                ir.mode = mode.clone();
            }
        });
        form.add_row("Day/night", &dropdown);
    }
    if form.is_empty() {
        form.add_note("The camera reports no image settings that can be changed.");
    }

    let notebook = gtk::Notebook::new();
    notebook.append_page(&form.widget(), Some(&gtk::Label::new(Some("Image"))));
    notebook.set_vexpand(true);
    let (buttons, status, apply_button) = button_row(window);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.append(&notebook);
    page.append(&buttons);

    apply_button.connect_clicked(move |button| {
        let changed = edited.borrow().clone();
        if changed == *original.borrow() {
            status.set_label("Nothing changed.");
            return;
        }
        button.set_sensitive(false);
        status.set_label("Saving…");
        let (camera, button, status, original, on_applied) =
            (camera.clone(), button.clone(), status.clone(), original.clone(), on_applied.clone());
        glib::spawn_future_local(async move {
            let for_thread = (camera.clone(), changed.clone());
            let result = gio::spawn_blocking(move || {
                let (camera, changed) = for_thread;
                let target = onvif_imaging::Target::connect(&camera.onvif_url(), &credentials(&camera)?)?;
                target.write(&changed)?;
                // Read back: a camera may accept the call but ignore a value.
                target.read()
            })
            .await;
            button.set_sensitive(true);
            match result {
                Ok(Ok(now)) => {
                    if now == changed {
                        status.set_label("Saved.");
                    } else {
                        status.set_label("Saved, but the camera did not take every change.");
                    }
                    *original.borrow_mut() = now;
                    on_applied(&camera.id, Applied { encoding_changed: false });
                }
                Ok(Err(err)) => {
                    eprintln!("lookout: {}: saving image settings failed: {err:#}", camera.name);
                    status.set_label(&format!("Not saved: {err:#}"));
                }
                Err(_) => status.set_label("Saving crashed."),
            }
        });
    });
    page
}

/// Status text, Close and Apply, along the bottom of a settings page.
fn button_row(window: &gtk::Window) -> (gtk::Box, gtk::Label, gtk::Button) {
    let status = gtk::Label::builder().xalign(0.0).hexpand(true).wrap(true).build();
    let close = gtk::Button::with_label("Close");
    let apply_button = gtk::Button::builder().label("Apply").css_classes(["suggested-action"]).build();
    let buttons = gtk::Box::builder()
        .spacing(8)
        .margin_start(12)
        .margin_end(12)
        .margin_top(8)
        .margin_bottom(12)
        .build();
    buttons.append(&status);
    buttons.append(&close);
    buttons.append(&apply_button);
    close.connect_clicked({
        let window = window.clone();
        move |_| window.close()
    });
    (buttons, status, apply_button)
}

/// The Set command's parameter: the edited object under its key, with the
/// channel, and without read-only fields that could contradict a change.
fn set_param(key: &str, edited: &Value, channel: usize) -> Value {
    let mut object = edited.clone();
    if let Some(map) = object.as_object_mut() {
        map.insert("channel".into(), json!(channel));
        if key == "Enc" {
            for stream in ["mainStream", "subStream"] {
                if let Some(s) = map.get_mut(stream).and_then(Value::as_object_mut) {
                    // Derived from "size"; a stale one could override it.
                    for derived in ["width", "height", "resolution"] {
                        s.remove(derived);
                    }
                }
            }
        }
    }
    json!({ key: object })
}

/// Cameras with several lenses list every lens's encodings, whichever is
/// asked for; `chnBit` says which lenses an entry is for. Keep one lens's.
fn keep_lens_encodings(range: &mut Value, lens: usize) {
    if let Some(entries) = range.get_mut("Enc").and_then(Value::as_array_mut) {
        entries.retain(|e| e["chnBit"].as_u64().is_none_or(|bits| bits >> lens & 1 == 1));
    }
}

/// The range entry for a stream at a given size. Reolink lists one entry
/// per main-stream resolution, each with its own frame rates and bitrates.
fn encoding_range<'a>(range: &'a Value, main_size: &str, stream: &str) -> Option<&'a Value> {
    let entries = range.as_array()?;
    entries
        .iter()
        .find(|e| e["mainStream"]["size"].as_str() == Some(main_size))
        .or_else(|| entries.first())
        .map(|e| &e[stream])
}

fn add_encoding(form: &Form, enc: &Section, stream: &'static str, title: &str) {
    form.add_heading(title);
    let edited = enc.edited.clone();
    let range = enc.range.clone();
    let current_size = || edited.borrow()["mainStream"]["size"].as_str().unwrap_or_default().to_string();

    // Resolution: only the main stream has a choice (one entry per size).
    let size_pointer = format!("/{stream}/size");
    if stream == "mainStream" {
        let sizes: Vec<Value> = range
            .as_array()
            .map(|entries| {
                entries.iter().filter_map(|e| e["mainStream"]["size"].as_str()).map(|s| json!(s)).collect()
            })
            .unwrap_or_default();
        if sizes.len() > 1 {
            form.add_choice(&edited, &size_pointer, "Resolution", sizes, |v| {
                v.as_str().unwrap_or_default().replace('*', " × ")
            });
        }
    } else if let Some(size) = edited.borrow().pointer(&size_pointer).and_then(Value::as_str) {
        form.add_text("Resolution", &size.replace('*', " × "));
    }

    let stream_range = encoding_range(&range, &current_size(), stream).cloned().unwrap_or(Value::Null);
    let fields: [Field; 3] = [
        ("vType", "Codec", |v| v.as_str().unwrap_or_default().to_uppercase().replace("H26", "H.26")),
        ("frameRate", "Frame rate", |v| format!("{} fps", v)),
        ("bitRate", "Bitrate", |v| format!("{} kbps", v)),
    ];
    for (field, label, format) in fields {
        let pointer = format!("/{stream}/{field}");
        let Some(options) = stream_range[field].as_array().cloned() else { continue };
        if edited.borrow().pointer(&pointer).is_none() {
            continue;
        }
        let choice = form.add_choice(&edited, &pointer, label, options, format);
        // When the main resolution changes, these options change with it.
        if field != "vType" {
            let (edited, range, pointer) = (edited.clone(), range.clone(), pointer.clone());
            form.on_change(&size_pointer, move || {
                let size = edited.borrow()["mainStream"]["size"].as_str().unwrap_or_default().to_string();
                let options = encoding_range(&range, &size, stream)
                    .and_then(|r| r[field].as_array().cloned())
                    .unwrap_or_default();
                let default = encoding_range(&range, &size, stream).map(|r| r["default"][field].clone());
                choice.reset(&edited, &pointer, options, format, default);
            });
        }
    }
}

// ---- A form of labelled controls bound to JSON values ----

struct Form {
    grid: gtk::Grid,
    rows: std::cell::Cell<i32>,
    /// Callbacks to run when the value at a pointer changes.
    listeners: Listeners,
}

impl Form {
    fn new() -> Self {
        let grid = gtk::Grid::builder()
            .row_spacing(10)
            .column_spacing(16)
            .margin_start(18)
            .margin_end(18)
            .margin_top(18)
            .margin_bottom(18)
            .build();
        Self { grid, rows: std::cell::Cell::new(0), listeners: Rc::default() }
    }

    fn widget(&self) -> gtk::ScrolledWindow {
        gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&self.grid).build()
    }

    fn is_empty(&self) -> bool {
        self.rows.get() == 0
    }

    fn next_row(&self) -> i32 {
        let row = self.rows.get();
        self.rows.set(row + 1);
        row
    }

    fn add_row(&self, label: &str, control: &impl IsA<gtk::Widget>) {
        let row = self.next_row();
        let label = gtk::Label::builder().label(label).xalign(0.0).build();
        self.grid.attach(&label, 0, row, 1, 1);
        control.set_hexpand(true);
        self.grid.attach(control, 1, row, 1, 1);
    }

    fn add_heading(&self, text: &str) {
        let row = self.next_row();
        let label = gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .margin_top(if row == 0 { 0 } else { 8 })
            .css_classes(["heading"])
            .build();
        self.grid.attach(&label, 0, row, 2, 1);
    }

    fn add_note(&self, text: &str) {
        let row = self.next_row();
        let label =
            gtk::Label::builder().label(text).xalign(0.0).wrap(true).css_classes(["dim-label"]).build();
        self.grid.attach(&label, 0, row, 2, 1);
    }

    fn add_text(&self, label: &str, text: &str) {
        self.add_row(label, &gtk::Label::builder().label(text).xalign(0.0).build());
    }

    fn on_change(&self, pointer: &str, callback: impl Fn() + 'static) {
        self.listeners.borrow_mut().push((pointer.to_string(), Box::new(callback)));
    }

    fn notify(listeners: &Listeners, pointer: &str) {
        for (p, callback) in listeners.borrow().iter() {
            if p == pointer {
                callback();
            }
        }
    }

    /// Pick a control from the range: {min,max} → slider, a list →
    /// dropdown, "boolean" → switch, {maxLen} → text field. Settings the
    /// camera does not report are skipped.
    fn add_auto(&self, section: &Section, pointer: &str, label: &str) {
        let Some(current) = section.edited.borrow().pointer(pointer).cloned() else { return };
        let Some(range) = section.range.pointer(pointer).cloned() else { return };
        let edited = section.edited.clone();
        match &range {
            Value::Object(r) if r.contains_key("min") && r.contains_key("max") => {
                let (min, max) = (r["min"].as_f64().unwrap_or(0.0), r["max"].as_f64().unwrap_or(255.0));
                let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, 1.0);
                scale.set_value(current.as_f64().unwrap_or(min));
                scale.set_draw_value(true);
                scale.set_digits(0);
                let pointer = pointer.to_string();
                scale.connect_value_changed(move |s| {
                    if let Some(v) = edited.borrow_mut().pointer_mut(&pointer) {
                        *v = json!(s.value().round() as i64);
                    }
                });
                self.add_row(label, &scale);
            }
            Value::Object(r) if r.contains_key("maxLen") => {
                let max = r["maxLen"].as_i64().unwrap_or(31) as i32;
                let entry =
                    gtk::Entry::builder().text(current.as_str().unwrap_or_default()).max_length(max).build();
                let pointer = pointer.to_string();
                entry.connect_changed(move |e| {
                    if let Some(v) = edited.borrow_mut().pointer_mut(&pointer) {
                        *v = json!(e.text().as_str());
                    }
                });
                self.add_row(label, &entry);
            }
            Value::String(kind) if kind == "boolean" => {
                let switch = gtk::Switch::builder()
                    .active(current.as_i64().unwrap_or(0) != 0 || current.as_bool() == Some(true))
                    .halign(gtk::Align::Start)
                    .build();
                let pointer = pointer.to_string();
                switch.connect_active_notify(move |s| {
                    if let Some(v) = edited.borrow_mut().pointer_mut(&pointer) {
                        // Keep the camera's own representation (0/1 or bool).
                        *v = if v.is_boolean() { json!(s.is_active()) } else { json!(s.is_active() as i64) };
                    }
                });
                self.add_row(label, &switch);
            }
            Value::Array(options) => {
                let options = options.clone();
                self.add_choice(&section.edited, pointer, label, options, |v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                });
            }
            _ => {}
        }
    }

    /// A dropdown of `options`, writing the chosen value at `pointer`.
    fn add_choice(
        &self,
        edited: &Rc<RefCell<Value>>,
        pointer: &str,
        label: &str,
        mut options: Vec<Value>,
        format: fn(&Value) -> String,
    ) -> Rc<Choice> {
        // A current value outside the list (the camera allows it, but does
        // not list it) is kept as an option, so opening the window changes nothing.
        if let Some(current) = edited.borrow().pointer(pointer) {
            if !options.contains(current) {
                options.insert(0, current.clone());
            }
        }
        let choice =
            Rc::new(Choice { dropdown: gtk::DropDown::builder().build(), options: RefCell::default() });
        choice.reset(edited, pointer, options, format, None);
        let (edited, pointer_owned, listeners) =
            (edited.clone(), pointer.to_string(), self.listeners.clone());
        let weak = Rc::downgrade(&choice);
        choice.dropdown.connect_selected_notify(move |d| {
            let Some(choice) = weak.upgrade() else { return };
            let Some(value) = choice.options.borrow().get(d.selected() as usize).cloned() else { return };
            let changed = {
                let mut edited = edited.borrow_mut();
                match edited.pointer_mut(&pointer_owned) {
                    Some(v) if *v != value => {
                        *v = value;
                        true
                    }
                    _ => false,
                }
            };
            if changed {
                Form::notify(&listeners, &pointer_owned);
            }
        });
        self.add_row(label, &choice.dropdown);
        choice
    }
}

/// A dropdown and the values behind its entries.
struct Choice {
    dropdown: gtk::DropDown,
    options: RefCell<Vec<Value>>,
}

impl Choice {
    /// Fill with `options` and select the current value, else `preferred`,
    /// else the first option; the selection is written back at `pointer`.
    fn reset(
        &self,
        edited: &Rc<RefCell<Value>>,
        pointer: &str,
        options: Vec<Value>,
        format: fn(&Value) -> String,
        preferred: Option<Value>,
    ) {
        let labels: Vec<String> = options.iter().map(format).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let current = edited.borrow().pointer(pointer).cloned();
        let index = [current, preferred]
            .into_iter()
            .flatten()
            .find_map(|v| options.iter().position(|o| *o == v))
            .unwrap_or(0);
        // Options first: changing the model fires the selection handler.
        *self.options.borrow_mut() = options.clone();
        self.dropdown.set_model(Some(&gtk::StringList::new(&labels)));
        self.dropdown.set_selected(index as u32);
        if let (Some(value), Some(v)) = (options.get(index), edited.borrow_mut().pointer_mut(pointer)) {
            *v = value.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc_range() -> Value {
        // The shape the RLC-810A reports (trimmed).
        json!([
            {"mainStream": {"size": "3840*2160", "bitRate": [4096, 8192], "frameRate": [25, 15],
                            "default": {"bitRate": 6144, "frameRate": 25}},
             "subStream": {"size": "640*360", "bitRate": [256, 512], "frameRate": [15, 10]}},
            {"mainStream": {"size": "2560*1440", "bitRate": [1024, 2048, 8192], "frameRate": [25, 15, 10],
                            "default": {"bitRate": 2048, "frameRate": 25}},
             "subStream": {"size": "640*360", "bitRate": [64, 256], "frameRate": [15, 7]}}
        ])
    }

    #[test]
    fn picks_encoding_range_by_main_resolution() {
        let range = enc_range();
        assert_eq!(
            encoding_range(&range, "2560*1440", "mainStream").unwrap()["bitRate"],
            json!([1024, 2048, 8192])
        );
        assert_eq!(encoding_range(&range, "2560*1440", "subStream").unwrap()["frameRate"], json!([15, 7]));
        // Unknown size: fall back to the first entry rather than nothing.
        assert_eq!(encoding_range(&range, "1*1", "mainStream").unwrap()["size"], "3840*2160");
    }

    #[test]
    fn encodings_of_the_other_lens_are_left_out() {
        let all = json!({"Enc": [{"chnBit": 1, "id": "wide"}, {"chnBit": 2, "id": "pt"}, {"id": "any"}]});
        let ids = |lens| {
            let mut range = all.clone();
            keep_lens_encodings(&mut range, lens);
            range["Enc"].as_array().unwrap().iter().map(|e| e["id"].clone()).collect::<Vec<_>>()
        };
        assert_eq!(ids(0), ["wide", "any"]);
        assert_eq!(ids(1), ["pt", "any"]);
    }

    #[test]
    fn set_param_adds_channel_and_drops_derived_fields() {
        let edited = json!({
            "audio": 1,
            "mainStream": {"size": "2560*1440", "width": 3840, "height": 2160, "resolution": 54, "bitRate": 2048},
            "subStream": {"size": "640*360", "width": 640, "height": 360, "bitRate": 256}
        });
        let param = set_param("Enc", &edited, 0);
        assert_eq!(param["Enc"]["channel"], 0);
        assert_eq!(param["Enc"]["mainStream"], json!({"size": "2560*1440", "bitRate": 2048}));
        assert_eq!(param["Enc"]["subStream"], json!({"size": "640*360", "bitRate": 256}));

        let image = set_param("Image", &json!({"bright": 140}), 1);
        assert_eq!(image, json!({"Image": {"bright": 140, "channel": 1}}));
    }
}
