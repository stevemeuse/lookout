//! Sidebar: saved cameras, and cameras found on the network that are not
//! saved yet. It only displays; every action goes to the window as an `Event`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::camera::SavedCamera;
use crate::discovery::{self, DiscoveredDevice};

pub enum Event {
    /// A saved camera was clicked.
    Open(String),
    /// An unsaved discovered camera was clicked.
    Add(DiscoveredDevice),
    EditLogin(String),
    Settings(String),
    /// Turn motion alerts on or off for a saved camera.
    SetAlerts(String, bool),
    Remove(String),
    /// A network scan finished.
    Scanned(Vec<DiscoveredDevice>),
}

pub struct Sidebar {
    pub widget: gtk::Box,
    inner: Rc<Inner>,
    scan: gtk::Button,
}

struct Inner {
    saved_list: gtk::ListBox,
    found_list: gtk::ListBox,
    saved: RefCell<Vec<SavedCamera>>,
    /// Discovered cameras that are not saved, in list order.
    found: RefCell<Vec<DiscoveredDevice>>,
    /// Problems to show under saved cameras, by camera id.
    problems: RefCell<HashMap<String, String>>,
    on_event: Box<dyn Fn(Event)>,
}

impl Sidebar {
    pub fn new(on_event: impl Fn(Event) + 'static) -> Self {
        let saved_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["navigation-sidebar"])
            .build();
        saved_list.set_placeholder(Some(&placeholder("No cameras yet. Click one below to add it.")));
        let found_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        found_list.set_placeholder(Some(&placeholder("No other cameras found.")));

        let scan = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Scan the network again")
            .css_classes(["lookout-pill"])
            .valign(gtk::Align::Center)
            .build();
        let note = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["lookout-dim", "caption"])
            .build();

        let found_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        found_header.append(&heading("On the network"));
        found_header.append(&scan);

        let lists = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        lists.append(&heading("Cameras"));
        lists.append(&saved_list);
        lists.append(&found_header);
        lists.append(&found_list);
        lists.append(&note);

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&lists)
            .build();
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_start(6)
            .margin_end(6)
            .margin_top(6)
            .margin_bottom(6)
            .width_request(260)
            .css_classes(["lookout-sidebar"])
            .build();
        widget.append(&scroller);

        let inner = Rc::new(Inner {
            saved_list,
            found_list,
            saved: RefCell::default(),
            found: RefCell::default(),
            problems: RefCell::default(),
            on_event: Box::new(on_event),
        });

        // Read what was clicked, release the borrow, then report it: the
        // handler may call back into the sidebar.
        inner.saved_list.connect_row_activated({
            let inner = Rc::downgrade(&inner);
            move |_, row| {
                let Some(inner) = inner.upgrade() else { return };
                let id = usize::try_from(row.index())
                    .ok()
                    .and_then(|i| inner.saved.borrow().get(i).map(|c| c.id.clone()));
                if let Some(id) = id {
                    (inner.on_event)(Event::Open(id));
                }
            }
        });
        inner.found_list.connect_row_activated({
            let inner = Rc::downgrade(&inner);
            move |_, row| {
                let Some(inner) = inner.upgrade() else { return };
                let device = usize::try_from(row.index())
                    .ok()
                    .and_then(|i| inner.found.borrow().get(i).cloned());
                if let Some(device) = device {
                    (inner.on_event)(Event::Add(device));
                }
            }
        });

        let start_scan = {
            let inner = Rc::downgrade(&inner);
            let (scan, note) = (scan.clone(), note.clone());
            Rc::new(move || {
                scan.set_sensitive(false);
                note.set_label("Scanning…");
                let (inner, scan, note) = (inner.clone(), scan.clone(), note.clone());
                glib::spawn_future_local(async move {
                    let result =
                        gio::spawn_blocking(|| discovery::discover(discovery::DEFAULT_TIMEOUT)).await;
                    scan.set_sensitive(true);
                    match result {
                        Ok(Ok(found)) => {
                            note.set_label(&match found.len() {
                                0 => "No ONVIF cameras answered. Check that ONVIF is on in each camera's settings.".into(),
                                1 => "1 ONVIF camera on the network.".into(),
                                n => format!("{n} ONVIF cameras on the network."),
                            });
                            if let Some(inner) = inner.upgrade() {
                                (inner.on_event)(Event::Scanned(found));
                            }
                        }
                        Ok(Err(err)) => note.set_label(&format!("Scan failed: {err}")),
                        Err(_) => note.set_label("Scan failed."),
                    }
                });
            })
        };
        scan.connect_clicked({
            let start_scan = start_scan.clone();
            move |_| start_scan()
        });
        start_scan();

        Self { widget, inner, scan }
    }

    /// Scan the network again (as the refresh button does).
    pub fn scan(&self) {
        if self.scan.is_sensitive() {
            self.scan.emit_clicked();
        }
    }

    /// Show `saved`, and the `discovered` cameras that are not among them.
    pub fn set_cameras(&self, saved: &[SavedCamera], discovered: &[DiscoveredDevice]) {
        let found: Vec<DiscoveredDevice> = discovered
            .iter()
            .filter(|d| {
                let host = d.host.to_string();
                !saved.iter().any(|c| c.id == d.endpoint || c.host == host)
            })
            .cloned()
            .collect();
        *self.inner.saved.borrow_mut() = saved.to_vec();
        *self.inner.found.borrow_mut() = found;
        self.render();
    }

    /// Show a problem (e.g. a wrong password) under a saved camera, or clear it.
    pub fn set_problem(&self, camera_id: &str, problem: Option<&str>) {
        let mut problems = self.inner.problems.borrow_mut();
        let changed = match problem {
            Some(p) => problems.insert(camera_id.to_string(), p.to_string()).as_deref() != Some(p),
            None => problems.remove(camera_id).is_some(),
        };
        drop(problems);
        if changed {
            self.render();
        }
    }

    /// Highlight the saved camera being shown.
    pub fn select(&self, camera_id: Option<&str>) {
        let index = camera_id.and_then(|id| self.inner.saved.borrow().iter().position(|c| c.id == id));
        match index.and_then(|i| self.inner.saved_list.row_at_index(i as i32)) {
            Some(row) => self.inner.saved_list.select_row(Some(&row)),
            None => self.inner.saved_list.unselect_all(),
        }
    }

    fn render(&self) {
        let inner = &self.inner;
        let selected = inner
            .saved_list
            .selected_row()
            .and_then(|r| usize::try_from(r.index()).ok())
            .and_then(|i| inner.saved.borrow().get(i).map(|c| c.id.clone()));

        inner.saved_list.remove_all();
        for camera in inner.saved.borrow().iter() {
            let problem = inner.problems.borrow().get(&camera.id).cloned();
            inner.saved_list.append(&self.saved_row(camera, problem.as_deref()));
        }
        inner.found_list.remove_all();
        for device in inner.found.borrow().iter() {
            inner.found_list.append(&found_row(device));
        }
        self.select(selected.as_deref());
    }

    fn saved_row(&self, camera: &SavedCamera, problem: Option<&str>) -> gtk::ListBoxRow {
        let detail = match problem {
            Some(problem) => format!("{} · {problem}", camera.host),
            None => camera.host.clone(),
        };
        let labels = labels(&camera.name, &detail, problem.is_some());

        let menu = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        let popover = gtk::Popover::builder().child(&menu).build();
        for (label, make_event) in [
            ("Settings…", Event::Settings as fn(String) -> Event),
            ("Edit login…", Event::EditLogin as fn(String) -> Event),
            ("Remove", Event::Remove as fn(String) -> Event),
        ] {
            let button = gtk::Button::builder().label(label).css_classes(["flat"]).build();
            let inner = Rc::downgrade(&self.inner);
            let (id, popover) = (camera.id.clone(), popover.clone());
            button.connect_clicked(move |_| {
                popover.popdown();
                if let Some(inner) = inner.upgrade() {
                    (inner.on_event)(make_event(id.clone()));
                }
            });
            menu.append(&button);
        }
        let alerts = gtk::CheckButton::builder()
            .label("Motion alerts")
            .active(camera.alerts)
            .tooltip_text("Notify about motion, people and doorbell rings")
            .margin_start(6)
            .margin_end(6)
            .build();
        {
            let inner = Rc::downgrade(&self.inner);
            let (id, popover) = (camera.id.clone(), popover.clone());
            alerts.connect_toggled(move |check| {
                popover.popdown();
                if let Some(inner) = inner.upgrade() {
                    (inner.on_event)(Event::SetAlerts(id.clone(), check.is_active()));
                }
            });
        }
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        menu.append(&alerts);
        let menu_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Camera options")
            .css_classes(["lookout-pill"])
            .valign(gtk::Align::Center)
            .popover(&popover)
            .build();

        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&labels);
        content.append(&menu_button);
        gtk::ListBoxRow::builder().child(&content).build()
    }
}

fn found_row(device: &DiscoveredDevice) -> gtk::ListBoxRow {
    let name = device.display_name();
    let detail = match &device.hardware {
        Some(model) if *model != name => format!("{} · {model}", device.host),
        _ => device.host.to_string(),
    };
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&labels(&name, &detail, false));
    content.append(
        &gtk::Image::builder()
            .icon_name("list-add-symbolic")
            .css_classes(["lookout-dim"])
            .build(),
    );
    gtk::ListBoxRow::builder()
        .child(&content)
        .tooltip_text("Add this camera")
        .build()
}

/// A name line and a detail line (red when it describes a problem).
fn labels(name: &str, detail: &str, problem: bool) -> gtk::Box {
    let name = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["lookout-name"])
        .build();
    let detail = gtk::Label::builder()
        .label(detail)
        .xalign(0.0)
        .wrap(true)
        .css_classes(if problem { ["lookout-bad", "caption"] } else { ["lookout-dim", "caption"] })
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .margin_top(5)
        .margin_bottom(5)
        .margin_start(4)
        .build();
    content.append(&name);
    content.append(&detail);
    content
}

fn heading(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text.to_uppercase())
        .xalign(0.0)
        .hexpand(true)
        .margin_top(6)
        .margin_start(4)
        .css_classes(["lookout-label"])
        .build()
}

fn placeholder(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .margin_start(8)
        .margin_end(8)
        .margin_top(6)
        .margin_bottom(6)
        .css_classes(["lookout-dim", "caption"])
        .build()
}
