//! Sidebar listing the cameras found by WS-Discovery.

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::IpAddr;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::discovery::{self, DiscoveredDevice};

pub struct Sidebar {
    pub widget: gtk::Box,
    /// Each row's detail label and its normal text, by camera IP.
    details: Rc<RefCell<HashMap<IpAddr, (gtk::Label, String)>>>,
}

impl Sidebar {
    /// Show a problem (e.g. a wrong password) under a camera, or clear it.
    pub fn set_problem(&self, host: IpAddr, problem: Option<&str>) {
        if let Some((label, normal)) = self.details.borrow().get(&host) {
            match problem {
                Some(problem) => {
                    label.set_label(&format!("{normal} · {problem}"));
                    label.add_css_class("error");
                    label.remove_css_class("dim-label");
                }
                None => {
                    label.set_label(normal);
                    label.remove_css_class("error");
                    label.add_css_class("dim-label");
                }
            }
        }
    }
}

/// Build the sidebar. It scans once at startup; `on_select` runs when the
/// user clicks a camera.
pub fn build(on_select: impl Fn(&DiscoveredDevice) + 'static) -> Sidebar {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .build();
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    let scan = gtk::Button::with_label("Scan network");
    let note = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label"])
        .build();

    let sidebar = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_start(6)
        .margin_end(6)
        .margin_top(6)
        .margin_bottom(6)
        .width_request(240)
        .build();
    sidebar.append(&scan);
    sidebar.append(&scroller);
    sidebar.append(&note);

    let devices: Rc<RefCell<Vec<DiscoveredDevice>>> = Rc::default();
    let details: Rc<RefCell<HashMap<IpAddr, (gtk::Label, String)>>> = Rc::default();

    list.connect_row_activated({
        let devices = devices.clone();
        move |_, row| {
            if let Some(device) = usize::try_from(row.index())
                .ok()
                .and_then(|i| devices.borrow().get(i).cloned())
            {
                on_select(&device);
            }
        }
    });

    let start_scan = {
        let (scan, list, note, details) = (scan.clone(), list.clone(), note.clone(), details.clone());
        move || {
            scan.set_sensitive(false);
            note.set_label("Scanning…");
            let (scan, list, note, devices, details) =
                (scan.clone(), list.clone(), note.clone(), devices.clone(), details.clone());
            glib::spawn_future_local(async move {
                let result =
                    gio::spawn_blocking(|| discovery::discover(discovery::DEFAULT_TIMEOUT)).await;
                scan.set_sensitive(true);
                match result {
                    Ok(Ok(found)) => {
                        list.remove_all();
                        let mut details = details.borrow_mut();
                        details.clear();
                        for device in &found {
                            let (row, detail, text) = device_row(device);
                            list.append(&row);
                            details.insert(device.host, (detail, text));
                        }
                        note.set_label(&match found.len() {
                            0 => "No ONVIF cameras answered. Check that ONVIF is on in each camera's settings.".into(),
                            1 => "1 camera found.".into(),
                            n => format!("{n} cameras found."),
                        });
                        *devices.borrow_mut() = found;
                    }
                    Ok(Err(err)) => note.set_label(&format!("Scan failed: {err}")),
                    Err(_) => note.set_label("Scan failed."),
                }
            });
        }
    };
    let start_scan = Rc::new(start_scan);
    scan.connect_clicked({
        let f = start_scan.clone();
        move |_| f()
    });
    start_scan();

    Sidebar { widget: sidebar, details }
}

/// The row, its detail label and the label's normal text.
fn device_row(device: &DiscoveredDevice) -> (gtk::ListBoxRow, gtk::Label, String) {
    let name = gtk::Label::builder()
        .label(device.display_name())
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let detail = match &device.hardware {
        Some(model) if *model != device.display_name() => format!("{} · {model}", device.host),
        _ => device.host.to_string(),
    };
    let text = detail;
    let detail = gtk::Label::builder()
        .label(&text)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label", "caption"])
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .margin_top(5)
        .margin_bottom(5)
        .margin_start(4)
        .build();
    content.append(&name);
    content.append(&detail);
    (gtk::ListBoxRow::builder().child(&content).build(), detail, text)
}
