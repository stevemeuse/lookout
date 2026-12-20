//! Sidebar: views, saved cameras, and cameras found on the network that are
//! not saved yet. It only displays; every action goes to the window as an `Event`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::camera::SavedCamera;
use crate::config::View;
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
    /// A saved camera was dragged to just before another (by id), or to the
    /// end of the list (None).
    Move(String, Option<String>),
    /// A network scan finished.
    Scanned(Vec<DiscoveredDevice>),
    /// Show a custom view in the grid (by id), or all cameras (None).
    ShowView(Option<String>),
    NewView,
    EditView(String),
    DeleteView(String),
}

pub struct Sidebar {
    pub widget: gtk::Box,
    inner: Rc<Inner>,
    scan: gtk::Button,
}

struct Inner {
    views_list: gtk::ListBox,
    views: RefCell<Vec<View>>,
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
        let note =
            gtk::Label::builder().wrap(true).xalign(0.0).css_classes(["lookout-dim", "caption"]).build();

        let found_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        found_header.append(&heading("On the network"));
        found_header.append(&scan);

        let views_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["navigation-sidebar"])
            .build();
        let new_view = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("New view: pick a grid size, then drag cameras into it")
            .css_classes(["lookout-pill"])
            .valign(gtk::Align::Center)
            .build();
        let views_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        views_header.append(&heading("Views"));
        views_header.append(&new_view);

        let lists = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
        lists.append(&views_header);
        lists.append(&views_list);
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
            views_list,
            views: RefCell::default(),
            saved_list,
            found_list,
            saved: RefCell::default(),
            found: RefCell::default(),
            problems: RefCell::default(),
            on_event: Box::new(on_event),
        });

        // Drag a saved camera to reorder the list (and so the grid).
        let drop = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::MOVE);
        drop.connect_motion({
            let inner = Rc::downgrade(&inner);
            move |_, _, y| {
                if let Some(inner) = inner.upgrade() {
                    inner.mark_drop(y);
                }
                gdk::DragAction::MOVE
            }
        });
        drop.connect_leave({
            let inner = Rc::downgrade(&inner);
            move |_| {
                if let Some(inner) = inner.upgrade() {
                    inner.clear_drop_marks();
                }
            }
        });
        drop.connect_drop({
            let inner = Rc::downgrade(&inner);
            move |_, value, _, y| {
                let (Some(inner), Ok(id)) = (inner.upgrade(), value.get::<String>()) else { return false };
                inner.clear_drop_marks();
                let Some(before) = inner.drop_before(y) else { return false };
                // After the drop is done: handling the move rebuilds the rows.
                let weak = Rc::downgrade(&inner);
                glib::idle_add_local_once(move || {
                    if let Some(inner) = weak.upgrade() {
                        (inner.on_event)(Event::Move(id, before));
                    }
                });
                true
            }
        });
        inner.saved_list.add_controller(drop);

        new_view.connect_clicked({
            let inner = Rc::downgrade(&inner);
            move |_| {
                if let Some(inner) = inner.upgrade() {
                    (inner.on_event)(Event::NewView);
                }
            }
        });
        // Row 0 is "All cameras", then the views in order.
        inner.views_list.connect_row_activated({
            let inner = Rc::downgrade(&inner);
            move |_, row| {
                let Some(inner) = inner.upgrade() else { return };
                let view = usize::try_from(row.index() - 1)
                    .ok()
                    .and_then(|i| inner.views.borrow().get(i).map(|v| v.id.clone()));
                (inner.on_event)(Event::ShowView(view));
            }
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
                let device =
                    usize::try_from(row.index()).ok().and_then(|i| inner.found.borrow().get(i).cloned());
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

    /// Show the views, and mark `active` (None: all cameras) as shown.
    pub fn set_views(&self, views: &[View], active: Option<&str>) {
        *self.inner.views.borrow_mut() = views.to_vec();
        let list = &self.inner.views_list;
        list.remove_all();
        list.append(&self.view_row(None));
        for view in views {
            list.append(&self.view_row(Some(view)));
        }
        let index = active.and_then(|id| views.iter().position(|v| v.id == id)).map_or(0, |i| i + 1);
        list.select_row(list.row_at_index(index as i32).as_ref());
    }

    fn view_row(&self, view: Option<&View>) -> gtk::ListBoxRow {
        let Some(view) = view else {
            let content = labels("All cameras", "Every camera · View ▸ Grid layout", false);
            return gtk::ListBoxRow::builder().child(&content).build();
        };
        let size = super::layout::LAYOUTS
            .iter()
            .find(|(value, _)| *value == view.layout)
            .map_or(view.layout.clone(), |(_, label)| label.replace('_', ""));
        let count = view.slots.iter().filter(|id| !id.is_empty()).count();
        let detail = match count {
            0 => format!("{size} · empty"),
            1 => format!("{size} · 1 camera"),
            n => format!("{size} · {n} cameras"),
        };
        let menu = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        let popover = gtk::Popover::builder().child(&menu).build();
        for (label, make_event) in [
            ("Name and size…", Event::EditView as fn(String) -> Event),
            ("Delete", Event::DeleteView as fn(String) -> Event),
        ] {
            let button = gtk::Button::builder().label(label).css_classes(["flat"]).build();
            let inner = Rc::downgrade(&self.inner);
            let (id, popover) = (view.id.clone(), popover.clone());
            button.connect_clicked(move |_| {
                popover.popdown();
                if let Some(inner) = inner.upgrade() {
                    (inner.on_event)(make_event(id.clone()));
                }
            });
            menu.append(&button);
        }
        let menu_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("View options")
            .css_classes(["lookout-pill"])
            .valign(gtk::Align::Center)
            .popover(&popover)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&labels(&view.name, &detail, false));
        content.append(&menu_button);
        gtk::ListBoxRow::builder().child(&content).build()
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

    /// Highlight a saved camera that was just moved, and give it the
    /// keyboard focus (rebuilding the rows otherwise leaves both on the
    /// first one).
    pub fn highlight(&self, camera_id: &str) {
        self.select(Some(camera_id));
        if let Some(row) = self.inner.saved_list.selected_row() {
            row.grab_focus();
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
        let saved = inner.saved.borrow();
        for (index, camera) in saved.iter().enumerate() {
            let problem = inner.problems.borrow().get(&camera.id).cloned();
            // Where Move up / Move down put it: before the camera above, or
            // before the one two below (the end of the list past the last).
            let up = index.checked_sub(1).map(|i| Some(saved[i].id.clone()));
            let down = (index + 1 < saved.len()).then(|| saved.get(index + 2).map(|c| c.id.clone()));
            inner.saved_list.append(&self.saved_row(camera, problem.as_deref(), [up, down]));
        }
        drop(saved);
        inner.found_list.remove_all();
        for device in inner.found.borrow().iter() {
            inner.found_list.append(&found_row(device));
        }
        self.select(selected.as_deref());
    }

    /// `moves`: where Move up and Move down put the camera (see Event::Move),
    /// or None where it cannot move that way.
    fn saved_row(
        &self,
        camera: &SavedCamera,
        problem: Option<&str>,
        moves: [Option<Option<String>>; 2],
    ) -> gtk::ListBoxRow {
        let detail = match problem {
            Some(problem) => format!("{} · {problem}", camera.host),
            None => camera.host.clone(),
        };
        let labels = labels(&camera.name, &detail, problem.is_some());

        let menu = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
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
        for (label, before) in ["Move up", "Move down"].into_iter().zip(moves) {
            let button =
                gtk::Button::builder().label(label).sensitive(before.is_some()).css_classes(["flat"]).build();
            let inner = Rc::downgrade(&self.inner);
            let (id, popover) = (camera.id.clone(), popover.clone());
            button.connect_clicked(move |_| {
                popover.popdown();
                let Some(before) = before.clone() else { return };
                // After the popover closes: the move rebuilds the rows.
                let (inner, id) = (inner.clone(), id.clone());
                glib::idle_add_local_once(move || {
                    if let Some(inner) = inner.upgrade() {
                        (inner.on_event)(Event::Move(id, before));
                    }
                });
            });
            menu.append(&button);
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
        let row = gtk::ListBoxRow::builder()
            .child(&content)
            .tooltip_text("Drag to reorder, or onto a custom view's grid")
            .build();
        row.add_controller(drag_source(&camera.id));
        row
    }
}

impl Inner {
    /// Where a drop at `y` (in the saved list) puts the camera: before the
    /// camera with this id, or at the end (None). None if not over the list.
    fn drop_before(&self, y: f64) -> Option<Option<String>> {
        let (index, below) = self.drop_slot(y)?;
        let saved = self.saved.borrow();
        let index = if below { index + 1 } else { index };
        Some(saved.get(index).map(|c| c.id.clone()))
    }

    /// The row under `y` and whether `y` is in its lower half. Past the last
    /// row: below the last row.
    fn drop_slot(&self, y: f64) -> Option<(usize, bool)> {
        let list = &self.saved_list;
        let row = list.row_at_y(y as i32).or_else(|| {
            let count = self.saved.borrow().len();
            (count > 0).then(|| list.row_at_index(count as i32 - 1)).flatten()
        })?;
        let bounds = row.compute_bounds(list)?;
        let below = y as f32 > bounds.y() + bounds.height() / 2.0;
        Some((usize::try_from(row.index()).ok()?, below))
    }

    /// Show a line where a drop at `y` would put the camera.
    fn mark_drop(&self, y: f64) {
        self.clear_drop_marks();
        if let Some((index, below)) = self.drop_slot(y) {
            if let Some(row) = self.saved_list.row_at_index(index as i32) {
                row.add_css_class(if below { "lookout-drop-below" } else { "lookout-drop-above" });
            }
        }
    }

    fn clear_drop_marks(&self) {
        let mut child = self.saved_list.first_child();
        while let Some(row) = child {
            row.remove_css_class("lookout-drop-above");
            row.remove_css_class("lookout-drop-below");
            child = row.next_sibling();
        }
    }
}

/// Lets a saved camera's row be dragged; the drag carries the camera id.
fn drag_source(id: &str) -> gtk::DragSource {
    let source = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
    // Where the row was grabbed, so the drag image stays under the pointer.
    let grabbed = Rc::new(Cell::new((0.0, 0.0)));
    source.connect_prepare({
        let (id, grabbed) = (id.to_string(), grabbed.clone());
        move |_, x, y| {
            grabbed.set((x, y));
            Some(gdk::ContentProvider::for_value(&id.to_value()))
        }
    });
    source.connect_drag_begin(move |source, _| {
        if let Some(row) = source.widget() {
            let (x, y) = grabbed.get();
            source.set_icon(Some(&gtk::WidgetPaintable::new(Some(&row))), x as i32, y as i32);
            row.add_css_class("lookout-dragging");
        }
    });
    source.connect_drag_end(|source, _, _| {
        if let Some(row) = source.widget() {
            row.remove_css_class("lookout-dragging");
        }
    });
    source
}

fn found_row(device: &DiscoveredDevice) -> gtk::ListBoxRow {
    let name = device.display_name();
    let detail = match &device.hardware {
        Some(model) if *model != name => format!("{} · {model}", device.host),
        _ => device.host.to_string(),
    };
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&labels(&name, &detail, false));
    content
        .append(&gtk::Image::builder().icon_name("list-add-symbolic").css_classes(["lookout-dim"]).build());
    gtk::ListBoxRow::builder().child(&content).tooltip_text("Add this camera").build()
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
