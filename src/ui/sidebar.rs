//! Sidebar listing the cameras found by WS-Discovery.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::discovery::{self, DiscoveredDevice};

/// Build the sidebar. It scans once at startup; `on_select` runs when the
/// user clicks a camera.
pub fn build(on_select: impl Fn(&DiscoveredDevice) + 'static) -> gtk::Box {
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
        let (scan, list, note) = (scan.clone(), list.clone(), note.clone());
        move || {
            scan.set_sensitive(false);
            note.set_label("Scanning…");
            let (scan, list, note, devices) =
                (scan.clone(), list.clone(), note.clone(), devices.clone());
            glib::spawn_future_local(async move {
                let result =
                    gio::spawn_blocking(|| discovery::discover(discovery::DEFAULT_TIMEOUT)).await;
                scan.set_sensitive(true);
                match result {
                    Ok(Ok(found)) => {
                        list.remove_all();
                        for device in &found {
                            list.append(&device_row(device));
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

    sidebar
}

fn device_row(device: &DiscoveredDevice) -> gtk::ListBoxRow {
    let name = gtk::Label::builder()
        .label(device.display_name())
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let detail = match &device.hardware {
        Some(model) if *model != device.display_name() => format!("{} · {model}", device.host),
        _ => device.host.to_string(),
    };
    let detail = gtk::Label::builder()
        .label(detail)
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
    gtk::ListBoxRow::builder().child(&content).build()
}
