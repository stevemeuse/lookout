//! Main window: enter a camera, play its stream.
//!
//! This is the first-window placeholder for milestone 1. The camera list,
//! discovery results and the grid view will replace the entry fields.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;

use crate::camera::{Credentials, StreamKind};
use crate::reolink;
use crate::video::Player;

pub fn build_main_window(app: &gtk::Application, initial: Option<&str>) {
    let address = gtk::Entry::builder()
        .placeholder_text("Camera IP or rtsp:// URL")
        .text(initial.unwrap_or_default())
        .width_chars(28)
        .build();
    let username = gtk::Entry::builder()
        .placeholder_text("User")
        .text("admin")
        .width_chars(10)
        .build();
    let password = gtk::PasswordEntry::builder()
        .placeholder_text("Password")
        .show_peek_icon(true)
        .build();
    let main_stream = gtk::CheckButton::builder()
        .label("Main stream")
        .active(true)
        .build();
    let connect = gtk::Button::builder()
        .label("Connect")
        .css_classes(["suggested-action"])
        .build();

    let header = gtk::HeaderBar::new();
    header.pack_start(&address);
    header.pack_start(&username);
    header.pack_start(&password);
    header.pack_end(&connect);
    header.pack_end(&main_stream);

    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .hexpand(true)
        .vexpand(true)
        .build();
    let status = gtk::Label::builder()
        .label("Enter a camera address and press Connect.")
        .xalign(0.0)
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(4)
        .build();

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&picture);
    content.append(&status);

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("mp-cam")
        .default_width(1280)
        .default_height(800)
        .titlebar(&header)
        .child(&content)
        .build();

    let player: Rc<RefCell<Option<Player>>> = Rc::default();

    let on_connect = {
        let (address, username, password, main_stream) =
            (address.clone(), username.clone(), password.clone(), main_stream.clone());
        let (picture, status) = (picture.clone(), status.clone());
        move || {
            // Stop the old stream first so only one connection is open.
            player.borrow_mut().take();

            let input = address.text().trim().to_string();
            if input.is_empty() {
                status.set_label("Enter a camera IP address or rtsp:// URL.");
                return;
            }
            let kind = if main_stream.is_active() { StreamKind::Main } else { StreamKind::Sub };
            let uri = if input.contains("://") {
                input
            } else {
                reolink::rtsp_url(&input, kind)
            };
            let user = username.text().to_string();
            let credentials = (!user.is_empty()).then(|| Credentials {
                username: user,
                password: password.text().to_string(),
            });

            let result = Player::new(&uri, credentials).and_then(|mut p| {
                let status = status.clone();
                p.play(move |msg| status.set_label(&format!("Error: {msg}")))?;
                Ok(p)
            });
            match result {
                Ok(p) => {
                    picture.set_paintable(Some(&p.paintable));
                    status.set_label(&format!("Playing {uri}"));
                    *player.borrow_mut() = Some(p);
                }
                Err(err) => status.set_label(&format!("Error: {err:#}")),
            }
        }
    };
    let on_connect = Rc::new(on_connect);
    connect.connect_clicked({
        let f = on_connect.clone();
        move |_| f()
    });
    address.connect_activate({
        let f = on_connect.clone();
        move |_| f()
    });
    // A full URI (file://, or rtsp:// with credentials in it) can play at once.
    // A bare IP needs the password first, or the camera answers 401.
    match initial {
        Some(target) if target.contains("://") => on_connect(),
        Some(_) => {
            status.set_label("Enter the camera password and press Enter or Connect.");
            password.grab_focus();
        }
        None => {}
    }
    password.connect_activate({
        let f = on_connect.clone();
        move |_| f()
    });

    window.present();
}
