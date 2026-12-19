//! Main window: discovered cameras on the left, the playing stream on the right.
//!
//! The address and credential fields are a stopgap until cameras are saved
//! (with per-camera passwords in the keyring) and shown in a grid.

mod sidebar;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::net::IpAddr;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::camera::{Credentials, StreamKind};
use crate::discovery::DiscoveredDevice;
use crate::onvif::{self, CameraStreams, NotAuthorized};
use crate::reolink;
use crate::video::Player;

const AUTH_PROBLEM: &str = "wrong user name or password";

/// Everything the window's callbacks share.
struct State {
    address: gtk::Entry,
    username: gtk::Entry,
    password: gtk::PasswordEntry,
    main_stream: gtk::CheckButton,
    /// "video" (the picture) or "message" (progress and errors).
    view: gtk::Stack,
    picture: gtk::Picture,
    message: Message,
    status: gtk::Label,
    sidebar: OnceCell<sidebar::Sidebar>,
    player: RefCell<Option<Player>>,
    /// The camera last clicked in the sidebar.
    selected: RefCell<Option<DiscoveredDevice>>,
    /// ONVIF answers per host, so switching main/sub does not ask again.
    streams: RefCell<HashMap<String, CameraStreams>>,
    /// Bumped on every connect, so late answers or frames from an earlier
    /// connection cannot change what is shown for a newer one.
    generation: Cell<u64>,
}

/// The centered message shown instead of the video.
struct Message {
    widget: gtk::Box,
    spinner: gtk::Spinner,
    icon: gtk::Image,
    title: gtk::Label,
    detail: gtk::Label,
}

impl Message {
    fn new() -> Self {
        let spinner = gtk::Spinner::builder().width_request(32).height_request(32).build();
        let icon = gtk::Image::builder()
            .icon_name("dialog-error-symbolic")
            .pixel_size(48)
            .css_classes(["error"])
            .build();
        let title = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["title-2"])
            .build();
        let detail = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .max_width_chars(70)
            .css_classes(["dim-label"])
            .build();
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .build();
        widget.append(&spinner);
        widget.append(&icon);
        widget.append(&title);
        widget.append(&detail);
        Self { widget, spinner, icon, title, detail }
    }

    fn set(&self, busy: bool, error: bool, title: &str, detail: &str) {
        self.spinner.set_visible(busy);
        self.spinner.set_spinning(busy);
        self.icon.set_visible(error);
        self.title.set_label(title);
        self.detail.set_label(detail);
        self.detail.set_visible(!detail.is_empty());
    }
}

pub fn build_main_window(app: &gtk::Application, initial: Option<&str>) {
    let state = Rc::new(State {
        address: gtk::Entry::builder()
            .placeholder_text("Camera IP or rtsp:// URL")
            .text(initial.unwrap_or_default())
            .width_chars(28)
            .build(),
        username: gtk::Entry::builder()
            .placeholder_text("User")
            .text("admin")
            .width_chars(10)
            .build(),
        password: gtk::PasswordEntry::builder()
            .placeholder_text("Password")
            .show_peek_icon(true)
            .build(),
        main_stream: gtk::CheckButton::builder()
            .label("Main stream")
            .active(true)
            .build(),
        view: gtk::Stack::builder().hexpand(true).vexpand(true).build(),
        picture: gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .build(),
        message: Message::new(),
        status: gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build(),
        sidebar: OnceCell::new(),
        player: RefCell::default(),
        selected: RefCell::default(),
        streams: RefCell::default(),
        generation: Cell::new(0),
    });
    state.view.add_named(&state.picture, Some("video"));
    state.view.add_named(&state.message.widget, Some("message"));
    state.show_message(
        false,
        false,
        "No camera selected",
        "Pick a camera on the left, or enter an address and press Connect.",
    );

    let connect = gtk::Button::builder()
        .label("Connect")
        .css_classes(["suggested-action"])
        .build();

    let header = gtk::HeaderBar::new();
    header.pack_start(&state.address);
    header.pack_start(&state.username);
    header.pack_start(&state.password);
    header.pack_end(&connect);
    header.pack_end(&state.main_stream);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&state.view);
    content.append(&state.status);

    let sidebar = sidebar::build({
        let state = Rc::downgrade(&state);
        move |device| {
            if let Some(state) = state.upgrade() {
                state.select(device);
            }
        }
    });
    let paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .start_child(&sidebar.widget)
        .end_child(&content)
        .resize_start_child(false)
        .shrink_start_child(false)
        .build();
    let _ = state.sidebar.set(sidebar);

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("mp-cam")
        .default_width(1400)
        .default_height(820)
        .titlebar(&header)
        .child(&paned)
        .build();

    connect.connect_clicked({
        let state = state.clone();
        move |_| state.connect()
    });
    state.address.connect_activate({
        let state = state.clone();
        move |_| state.connect()
    });
    state.password.connect_activate({
        let state = state.clone();
        move |_| state.connect()
    });

    // A full URI (file://, or rtsp:// with credentials in it) can play at once.
    // A bare IP needs the password first, or the camera answers 401.
    match initial {
        Some(target) if target.contains("://") => state.connect(),
        Some(_) => {
            state.show_message(false, false, "Enter the camera password", "Then press Enter or Connect.");
            state.password.grab_focus();
        }
        None => {}
    }

    window.present();
}

impl State {
    fn select(self: &Rc<Self>, device: &DiscoveredDevice) {
        self.address.set_text(&device.host.to_string());
        *self.selected.borrow_mut() = Some(device.clone());
        if self.password.text().is_empty() {
            self.show_message(
                false,
                false,
                &format!("Enter the password for {}", device.display_name()),
                "Then press Enter or Connect.",
            );
            self.password.grab_focus();
        } else {
            // Same password as last time: connect at once.
            self.connect();
        }
    }

    fn credentials(&self) -> Option<Credentials> {
        let username = self.username.text().to_string();
        (!username.is_empty()).then(|| Credentials {
            username,
            password: self.password.text().to_string(),
        })
    }

    fn stream_kind(&self) -> StreamKind {
        if self.main_stream.is_active() { StreamKind::Main } else { StreamKind::Sub }
    }

    /// How to name the camera at `input` in messages.
    fn camera_name(&self, input: &str) -> String {
        match self.selected.borrow().as_ref() {
            Some(d) if d.host.to_string() == input => format!("{} ({input})", d.display_name()),
            _ => input.to_string(),
        }
    }

    fn show_message(&self, busy: bool, error: bool, title: &str, detail: &str) {
        self.message.set(busy, error, title, detail);
        self.view.set_visible_child_name("message");
        self.status.set_label("");
    }

    /// Show an error in the video area, in the status line and on stderr.
    fn show_error(&self, input: &str, error: &str) {
        let name = self.camera_name(input);
        eprintln!("mp-cam: {name}: {error}");
        if error == NotAuthorized.to_string() {
            self.show_message(
                false,
                true,
                &format!("{name} refused the login"),
                "Check the user name and password for this camera.",
            );
            self.mark_problem(input, Some(AUTH_PROBLEM));
        } else {
            self.show_message(false, true, &format!("Could not play {name}"), error);
        }
        self.status.set_label(&format!("Error: {name}: {error}"));
    }

    fn mark_problem(&self, input: &str, problem: Option<&str>) {
        if let (Some(sidebar), Ok(host)) = (self.sidebar.get(), input.parse::<IpAddr>()) {
            sidebar.set_problem(host, problem);
        }
    }

    fn connect(self: &Rc<Self>) {
        // Stop the old stream and clear its picture, so a frozen frame from
        // another camera is never mistaken for this one.
        self.player.borrow_mut().take();
        self.picture.set_paintable(None::<&gdk::Paintable>);
        let generation = self.generation.get() + 1;
        self.generation.set(generation);

        let input = self.address.text().trim().to_string();
        if input.is_empty() {
            self.show_message(false, false, "No camera selected", "Enter a camera IP address or rtsp:// URL.");
            return;
        }
        if input.contains("://") {
            self.play(&input, &input, input.clone());
            return;
        }
        let Some(credentials) = self.credentials() else {
            self.show_message(false, false, "Enter the camera user name", "");
            return;
        };

        if let Some(streams) = self.streams.borrow().get(&input) {
            self.play_onvif_stream(&input, streams);
            return;
        }

        // Ask the camera over ONVIF, off the main thread.
        let device_url = self
            .selected
            .borrow()
            .as_ref()
            .filter(|d| d.host.to_string() == input)
            .and_then(|d| d.device_service_url().map(String::from))
            // Not discovered: assume a Reolink camera (ONVIF on port 8000).
            .unwrap_or_else(|| format!("http://{input}:8000/onvif/device_service"));
        self.show_message(true, false, &format!("Connecting to {}…", self.camera_name(&input)), "");

        let state = self.clone();
        glib::spawn_future_local(async move {
            let result =
                gio::spawn_blocking(move || onvif::get_streams(&device_url, &credentials)).await;
            if state.generation.get() != generation {
                return; // The user has connected to something else since.
            }
            match result {
                Ok(Ok(streams)) => {
                    state.play_onvif_stream(&input, &streams);
                    state.streams.borrow_mut().insert(input, streams);
                }
                Ok(Err(err)) if err.downcast_ref::<NotAuthorized>().is_some() => {
                    state.show_error(&input, &err.to_string());
                }
                Ok(Err(err)) => {
                    // ONVIF may simply be turned off: try Reolink's fixed URL.
                    eprintln!("mp-cam: {}: ONVIF failed, trying Reolink's RTSP URL: {err:#}", state.camera_name(&input));
                    let uri = reolink::rtsp_url(&input, state.stream_kind());
                    let description = format!("{uri} (ONVIF failed: {err:#})");
                    state.play(&uri, &description, input);
                }
                Err(_) => state.show_error(&input, "the ONVIF request crashed"),
            }
        });
    }

    fn play_onvif_stream(self: &Rc<Self>, input: &str, streams: &CameraStreams) {
        let Some(profile) = streams.stream(self.stream_kind()) else {
            self.show_error(input, "the camera has no video stream");
            return;
        };
        let description = format!(
            "{} {} · {}x{} {}",
            streams.info.manufacturer, streams.info.model, profile.width, profile.height, profile.encoding
        );
        self.play(&profile.uri, &description, input.to_string());
    }

    /// Start playing `uri`. `description` goes in the status line once the
    /// first frame arrives; `input` is what the user entered (for messages).
    fn play(self: &Rc<Self>, uri: &str, description: &str, input: String) {
        let generation = self.generation.get();
        self.show_message(true, false, &format!("Connecting to {}…", self.camera_name(&input)), "");

        let result = Player::new(uri, self.credentials()).and_then(|mut p| {
            let state = Rc::downgrade(self);
            let input = input.clone();
            p.play(move |msg| {
                if let Some(state) = state.upgrade().filter(|s| s.generation.get() == generation) {
                    state.show_error(&input, &msg);
                }
            })?;
            Ok(p)
        });
        let player = match result {
            Ok(p) => p,
            Err(err) => return self.show_error(&input, &format!("{err:#}")),
        };

        // Switch to the video once the first frame has arrived.
        let state = Rc::downgrade(self);
        let description = description.to_string();
        player.paintable.connect_invalidate_contents(move |_| {
            let Some(state) = state.upgrade().filter(|s| s.generation.get() == generation) else {
                return;
            };
            if state.view.visible_child_name().as_deref() != Some("video") {
                state.view.set_visible_child_name("video");
                state.status.set_label(&format!("Playing {description}"));
                state.mark_problem(&input, None);
            }
        });
        self.picture.set_paintable(Some(&player.paintable));
        *self.player.borrow_mut() = Some(player);
    }
}
