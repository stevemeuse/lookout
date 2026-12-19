//! Main window: saved and discovered cameras on the left, the selected
//! camera's stream on the right.

mod camera_dialog;
mod sidebar;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use anyhow::anyhow;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::camera::{Credentials, SavedCamera, StreamKind};
use crate::config::{self, Config};
use crate::discovery::DiscoveredDevice;
use crate::onvif::{self, CameraStreams, NotAuthorized};
use crate::reolink;
use crate::secrets;
use crate::video::Player;
use camera_dialog::{Fields, Handle, Options};
use sidebar::{Event, Sidebar};

const AUTH_PROBLEM: &str = "wrong user name or password";

/// Everything the window's callbacks share.
struct State {
    window: OnceCell<gtk::ApplicationWindow>,
    main_stream: gtk::CheckButton,
    /// "video" (the picture) or "message" (progress and errors).
    view: gtk::Stack,
    picture: gtk::Picture,
    message: Message,
    status: gtk::Label,
    sidebar: OnceCell<Sidebar>,
    config: RefCell<Config>,
    /// Latest network scan.
    discovered: RefCell<Vec<DiscoveredDevice>>,
    /// The saved camera being shown.
    current: RefCell<Option<String>>,
    player: RefCell<Option<Player>>,
    /// ONVIF answers per camera id, so switching main/sub does not ask again.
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
    /// "Edit login…", shown when a camera refused its saved login.
    edit_login: gtk::Button,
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
        let edit_login = gtk::Button::builder()
            .label("Edit login…")
            .halign(gtk::Align::Center)
            .css_classes(["suggested-action"])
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
        widget.append(&edit_login);
        Self { widget, spinner, icon, title, detail, edit_login }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Info,
    Busy,
    Error,
    /// An error the user fixes by editing the login.
    LoginError,
}

pub fn build_main_window(app: &gtk::Application, initial: Option<&str>) {
    let (config, config_problem) = match Config::load() {
        Ok(config) => (config, None),
        Err(err) => {
            // Keep the unreadable file for the user instead of overwriting it.
            let path = config::path();
            let backup = path.with_extension("toml.bad");
            let _ = std::fs::rename(&path, &backup);
            eprintln!("mp-cam: {err:#}; moved it to {}", backup.display());
            (Config::default(), Some(format!("{err:#}. It was moved to {}.", backup.display())))
        }
    };

    let state = Rc::new(State {
        window: OnceCell::new(),
        main_stream: gtk::CheckButton::builder()
            .label("Main stream")
            .active(true)
            .tooltip_text("Full resolution. Off: the camera's low-resolution substream.")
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
        config: RefCell::new(config),
        discovered: RefCell::default(),
        current: RefCell::default(),
        player: RefCell::default(),
        streams: RefCell::default(),
        generation: Cell::new(0),
    });
    state.view.add_named(&state.picture, Some("video"));
    state.view.add_named(&state.message.widget, Some("message"));

    let add = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Add a camera by address")
        .build();
    let header = gtk::HeaderBar::new();
    header.pack_start(&add);
    header.pack_end(&state.main_stream);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&state.view);
    content.append(&state.status);

    let sidebar = Sidebar::new({
        let state = Rc::downgrade(&state);
        move |event| {
            if let Some(state) = state.upgrade() {
                state.handle_event(event);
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
    state.refresh_sidebar();

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("mp-cam")
        .default_width(1400)
        .default_height(820)
        .titlebar(&header)
        .child(&paned)
        .build();
    let _ = state.window.set(window.clone());

    add.connect_clicked({
        let state = state.clone();
        move |_| state.add_manual(None)
    });
    state.main_stream.connect_toggled({
        let state = state.clone();
        move |_| {
            let current = state.current.borrow().clone();
            if let Some(id) = current {
                state.open(&id);
            }
        }
    });
    state.message.edit_login.connect_clicked({
        let state = state.clone();
        move |_| {
            let current = state.current.borrow().clone();
            if let Some(id) = current {
                state.edit_login(&id);
            }
        }
    });

    window.present();

    if let Some(problem) = config_problem {
        state.show(Look::Error, "Could not read the saved cameras", &problem);
    } else if state.config.borrow().cameras.is_empty() {
        state.show(
            Look::Info,
            "No cameras yet",
            "Click a camera under \"On the network\" to add it, or use + to add one by address.",
        );
    } else {
        state.show(Look::Info, "Pick a camera on the left", "");
    }

    // `mp-cam <URI>` plays it without saving; `mp-cam <IP>` opens Add.
    match initial {
        Some(uri) if uri.contains("://") => state.play_unsaved(uri),
        Some(address) => state.add_manual(Some(address)),
        None => {}
    }
}

impl State {
    fn sidebar(&self) -> &Sidebar {
        self.sidebar.get().expect("sidebar is set at startup")
    }

    fn window(&self) -> &gtk::ApplicationWindow {
        self.window.get().expect("window is set at startup")
    }

    fn refresh_sidebar(&self) {
        self.sidebar()
            .set_cameras(&self.config.borrow().cameras, &self.discovered.borrow());
        self.sidebar().select(self.current.borrow().as_deref());
    }

    fn camera(&self, id: &str) -> Option<SavedCamera> {
        self.config.borrow().get(id).cloned()
    }

    fn stream_kind(&self) -> StreamKind {
        if self.main_stream.is_active() { StreamKind::Main } else { StreamKind::Sub }
    }

    fn handle_event(self: &Rc<Self>, event: Event) {
        match event {
            Event::Open(id) => self.open(&id),
            Event::Add(device) => self.add_discovered(&device),
            Event::EditLogin(id) => self.edit_login(&id),
            Event::Remove(id) => self.confirm_remove(&id),
            Event::Scanned(devices) => {
                let changed = self.config.borrow_mut().update_from_discovery(&devices);
                if changed {
                    // Some camera moved to a new IP: its cached URLs are stale.
                    self.streams.borrow_mut().clear();
                    self.save_config();
                }
                *self.discovered.borrow_mut() = devices;
                self.refresh_sidebar();
            }
        }
    }

    fn save_config(&self) -> bool {
        match self.config.borrow().save() {
            Ok(()) => true,
            Err(err) => {
                eprintln!("mp-cam: {err:#}");
                self.show(Look::Error, "Could not save the camera list", &format!("{err:#}"));
                false
            }
        }
    }

    // ---- Messages ----

    fn show(&self, look: Look, title: &str, detail: &str) {
        let m = &self.message;
        m.spinner.set_visible(look == Look::Busy);
        m.spinner.set_spinning(look == Look::Busy);
        m.icon.set_visible(matches!(look, Look::Error | Look::LoginError));
        m.edit_login.set_visible(look == Look::LoginError);
        m.title.set_label(title);
        m.detail.set_label(detail);
        m.detail.set_visible(!detail.is_empty());
        self.view.set_visible_child_name("message");
        self.status.set_label("");
    }

    /// Show an error for camera `id` (None for unsaved streams) in the video
    /// area, the status line, the sidebar and on stderr.
    fn show_error(&self, id: Option<&str>, name: &str, error: &str) {
        eprintln!("mp-cam: {name}: {error}");
        if error == NotAuthorized.to_string() && id.is_some() {
            self.show(
                Look::LoginError,
                &format!("{name} refused the login"),
                "The saved user name or password is wrong for this camera.",
            );
            if let Some(id) = id {
                self.sidebar().set_problem(id, Some(AUTH_PROBLEM));
            }
        } else {
            self.show(Look::Error, &format!("Could not play {name}"), error);
        }
        self.status.set_label(&format!("Error: {name}: {error}"));
    }

    // ---- Playing ----

    /// Stop the current stream and start a new connection attempt.
    fn begin_connection(&self, current: Option<&str>) -> u64 {
        self.player.borrow_mut().take();
        // Never leave another camera's frozen frame on screen.
        self.picture.set_paintable(None::<&gdk::Paintable>);
        *self.current.borrow_mut() = current.map(String::from);
        self.sidebar().select(current);
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        generation
    }

    fn open(self: &Rc<Self>, id: &str) {
        let Some(camera) = self.camera(id) else { return };
        let generation = self.begin_connection(Some(id));
        self.show(Look::Busy, &format!("Connecting to {}…", camera.name), "");

        let state = self.clone();
        glib::spawn_future_local(async move {
            let id = camera.id.clone();
            let password = gio::spawn_blocking(move || secrets::lookup(&id)).await;
            if state.generation.get() != generation {
                return; // The user picked something else meanwhile.
            }
            let password = match password {
                Ok(Ok(Some(password))) => password,
                Ok(Ok(None)) => {
                    eprintln!("mp-cam: {}: no password in the keyring", camera.name);
                    state.sidebar().set_problem(&camera.id, Some("no saved password"));
                    state.show(
                        Look::LoginError,
                        &format!("No password saved for {}", camera.name),
                        "It may have been deleted from the keyring.",
                    );
                    return;
                }
                Ok(Err(err)) => return state.show_error(Some(&camera.id), &camera.name, &format!("{err:#}")),
                Err(_) => return state.show_error(Some(&camera.id), &camera.name, "the keyring lookup crashed"),
            };
            let credentials = Credentials { username: camera.username.clone(), password };
            state.connect(camera, credentials, generation);
        });
    }

    fn connect(self: &Rc<Self>, camera: SavedCamera, credentials: Credentials, generation: u64) {
        if let Some(uri) = &camera.rtsp_url {
            let description = format!("{} · {uri}", camera.name);
            return self.play(uri, &description, Some(credentials), Some(&camera.id), &camera.name);
        }
        let cached = self.streams.borrow().get(&camera.id).cloned();
        if let Some(streams) = cached {
            return self.play_onvif_stream(&camera, &streams, credentials);
        }

        let state = self.clone();
        let device_url = camera.onvif_url();
        glib::spawn_future_local(async move {
            let onvif_credentials = credentials.clone();
            let result =
                gio::spawn_blocking(move || onvif::get_streams(&device_url, &onvif_credentials)).await;
            if state.generation.get() != generation {
                return;
            }
            match result {
                Ok(Ok(streams)) => {
                    state.play_onvif_stream(&camera, &streams, credentials);
                    state.streams.borrow_mut().insert(camera.id.clone(), streams);
                }
                Ok(Err(err)) if err.downcast_ref::<NotAuthorized>().is_some() => {
                    state.show_error(Some(&camera.id), &camera.name, &err.to_string());
                }
                Ok(Err(err)) => {
                    // ONVIF may simply be turned off: try Reolink's fixed URL.
                    eprintln!("mp-cam: {}: ONVIF failed, trying Reolink's RTSP URL: {err:#}", camera.name);
                    let uri = reolink::rtsp_url(&camera.host, state.stream_kind());
                    let description = format!("{uri} (ONVIF failed: {err:#})");
                    state.play(&uri, &description, Some(credentials), Some(&camera.id), &camera.name);
                }
                Err(_) => state.show_error(Some(&camera.id), &camera.name, "the ONVIF request crashed"),
            }
        });
    }

    fn play_onvif_stream(self: &Rc<Self>, camera: &SavedCamera, streams: &CameraStreams, credentials: Credentials) {
        let Some(profile) = streams.stream(self.stream_kind()) else {
            return self.show_error(Some(&camera.id), &camera.name, "the camera has no video stream");
        };
        let description = format!(
            "{} · {} {} · {}x{} {}",
            camera.name, streams.info.manufacturer, streams.info.model, profile.width, profile.height, profile.encoding
        );
        self.play(&profile.uri, &description, Some(credentials), Some(&camera.id), &camera.name);
    }

    /// Play a URI given on the command line, without saving it.
    fn play_unsaved(self: &Rc<Self>, uri: &str) {
        self.begin_connection(None);
        self.play(uri, uri, None, None, uri);
    }

    /// Start playing `uri`. `description` goes in the status line once the
    /// first frame arrives.
    fn play(self: &Rc<Self>, uri: &str, description: &str, credentials: Option<Credentials>, id: Option<&str>, name: &str) {
        let generation = self.generation.get();
        self.show(Look::Busy, &format!("Connecting to {name}…"), "");

        let (id, name) = (id.map(String::from), name.to_string());
        let result = Player::new(uri, credentials).and_then(|mut p| {
            let state = Rc::downgrade(self);
            let (id, name) = (id.clone(), name.clone());
            p.play(move |msg| {
                if let Some(state) = state.upgrade().filter(|s| s.generation.get() == generation) {
                    state.show_error(id.as_deref(), &name, &msg);
                }
            })?;
            Ok(p)
        });
        let player = match result {
            Ok(p) => p,
            Err(err) => return self.show_error(id.as_deref(), &name, &format!("{err:#}")),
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
                if let Some(id) = &id {
                    state.sidebar().set_problem(id, None);
                }
            }
        });
        self.picture.set_paintable(Some(&player.paintable));
        *self.player.borrow_mut() = Some(player);
    }

    // ---- Adding, editing and removing cameras ----

    fn add_discovered(self: &Rc<Self>, device: &DiscoveredDevice) {
        let name = device.display_name();
        let host = device.host.to_string();
        let options = Options {
            title: "Add camera",
            save_label: "Add",
            name: &name,
            address: &host,
            address_editable: false,
            username: "admin",
            password_optional: false,
            note: None,
        };
        let state = self.clone();
        let device = device.clone();
        camera_dialog::show(self.window(), options, move |fields, handle| {
            let camera = SavedCamera {
                id: device.endpoint.clone(),
                name: fields.name,
                host: device.host.to_string(),
                username: fields.username,
                device_url: device.device_service_url().map(String::from),
                rtsp_url: None,
            };
            state.save_camera(camera, Some(fields.password), handle);
        });
    }

    fn add_manual(self: &Rc<Self>, address: Option<&str>) {
        let options = Options {
            title: "Add camera",
            save_label: "Add",
            name: "",
            address: address.unwrap_or_default(),
            address_editable: true,
            username: "admin",
            password_optional: false,
            note: Some("Enter the camera's IP address, or a full rtsp:// stream URL for cameras without ONVIF."),
        };
        let state = self.clone();
        camera_dialog::show(self.window(), options, move |fields, handle| {
            let id = uuid::Uuid::new_v4().to_string();
            match camera_from_fields(id, fields) {
                Ok((camera, password)) => state.save_camera(camera, password, handle),
                Err(message) => handle.set_error(&message),
            }
        });
    }

    fn edit_login(self: &Rc<Self>, id: &str) {
        let Some(camera) = self.camera(id) else { return };
        let address = camera.rtsp_url.clone().unwrap_or_else(|| camera.host.clone());
        // Discovered cameras follow their address automatically.
        let address_editable = camera.device_url.is_none();
        let (name, username) = (camera.name.clone(), camera.username.clone());
        let options = Options {
            title: "Edit camera",
            save_label: "Save",
            name: &name,
            address: &address,
            address_editable,
            username: &username,
            password_optional: true,
            note: None,
        };
        let state = self.clone();
        camera_dialog::show(self.window(), options, move |fields, handle| {
            if !address_editable {
                let updated = SavedCamera {
                    name: fields.name.clone(),
                    username: fields.username.clone(),
                    ..camera.clone()
                };
                let password = (!fields.password.is_empty()).then_some(fields.password);
                return state.save_camera(updated, password, handle);
            }
            match camera_from_fields(camera.id.clone(), fields) {
                Ok((updated, password)) => state.save_camera(updated, password, handle),
                Err(message) => handle.set_error(&message),
            }
        });
    }

    /// Check the login with the camera, then save the camera to the config
    /// file and its password to the keyring. `password: None` keeps the
    /// saved password.
    fn save_camera(self: &Rc<Self>, camera: SavedCamera, password: Option<String>, handle: Handle) {
        handle.set_busy(true);
        let state = self.clone();
        glib::spawn_future_local(async move {
            let to_check = camera.clone();
            let result = gio::spawn_blocking(move || check_and_store_login(&to_check, password)).await;
            let streams = match result {
                Ok(Ok(streams)) => streams,
                Ok(Err(err)) if err.downcast_ref::<NotAuthorized>().is_some() => {
                    return handle.set_error("The camera refused this user name and password.");
                }
                Ok(Err(err)) => return handle.set_error(&format!("{err:#}")),
                Err(_) => return handle.set_error("Saving crashed."),
            };

            state.config.borrow_mut().upsert(camera.clone());
            if !state.save_config() {
                return handle.set_error("Could not save the camera list. See the main window.");
            }
            match streams {
                Some(streams) => state.streams.borrow_mut().insert(camera.id.clone(), streams),
                None => state.streams.borrow_mut().remove(&camera.id),
            };
            state.sidebar().set_problem(&camera.id, None);
            state.refresh_sidebar();
            handle.close();
            state.open(&camera.id);
        });
    }

    fn confirm_remove(self: &Rc<Self>, id: &str) {
        let Some(camera) = self.camera(id) else { return };
        let dialog = gtk::AlertDialog::builder()
            .modal(true)
            .message(format!("Remove {}?", camera.name))
            .detail("Its saved password is deleted from the keyring too.")
            .buttons(["Cancel", "Remove"])
            .cancel_button(0)
            .default_button(0)
            .build();
        let state = self.clone();
        dialog.choose(Some(self.window()), None::<&gio::Cancellable>, move |choice| {
            if choice == Ok(1) {
                state.remove(&camera.id);
            }
        });
    }

    fn remove(self: &Rc<Self>, id: &str) {
        self.config.borrow_mut().remove(id);
        if !self.save_config() {
            return;
        }
        self.streams.borrow_mut().remove(id);
        self.sidebar().set_problem(id, None);
        let id_owned = id.to_string();
        glib::spawn_future_local(async move {
            if let Ok(Err(err)) = gio::spawn_blocking(move || secrets::clear(&id_owned)).await {
                eprintln!("mp-cam: {err:#}");
            }
        });
        if self.current.borrow().as_deref() == Some(id) {
            self.begin_connection(None);
            self.show(Look::Info, "Camera removed", "");
        }
        self.refresh_sidebar();
    }
}

/// Runs off the main thread. Returns the camera's streams when ONVIF
/// answered (None when it is not used or not reachable).
fn check_and_store_login(camera: &SavedCamera, password: Option<String>) -> anyhow::Result<Option<CameraStreams>> {
    let password = match password {
        Some(password) => password,
        None => secrets::lookup(&camera.id)?
            .ok_or_else(|| anyhow!("No password is saved for this camera: enter one."))?,
    };
    let credentials = Credentials { username: camera.username.clone(), password };
    let streams = if camera.rtsp_url.is_some() {
        None
    } else {
        match onvif::get_streams(&camera.onvif_url(), &credentials) {
            Ok(streams) => Some(streams),
            Err(err) if err.downcast_ref::<NotAuthorized>().is_some() => return Err(err),
            // ONVIF unreachable or off: save anyway, playing falls back to RTSP.
            Err(err) => {
                eprintln!("mp-cam: {}: could not check the login over ONVIF: {err:#}", camera.name);
                None
            }
        }
    };
    let label = format!("mp-cam camera: {} ({})", camera.name, camera.host);
    secrets::store(&camera.id, &label, &credentials.password)?;
    Ok(streams)
}

/// Build a camera from the manual Add/Edit fields.
fn camera_from_fields(id: String, fields: Fields) -> Result<(SavedCamera, Option<String>), String> {
    let password = (!fields.password.is_empty()).then_some(fields.password);
    let (host, rtsp_url) = if fields.address.contains("://") {
        let authority = fields
            .address
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or_default();
        if authority.contains('@') {
            // It would end up in the config file in plain text.
            return Err("Leave the user name and password out of the URL: enter them below.".into());
        }
        let host = authority.split(':').next().unwrap_or_default().to_string();
        if host.is_empty() {
            return Err("That URL has no host.".into());
        }
        (host, Some(fields.address))
    } else {
        (fields.address, None)
    };
    let camera = SavedCamera {
        id,
        name: fields.name,
        host,
        username: fields.username,
        device_url: None,
        rtsp_url,
    };
    Ok((camera, password))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(address: &str) -> Fields {
        Fields {
            name: "Cam".into(),
            address: address.into(),
            username: "admin".into(),
            password: "pw".into(),
        }
    }

    #[test]
    fn manual_ip_uses_onvif() {
        let (camera, password) = camera_from_fields("x".into(), fields("192.0.2.50")).unwrap();
        assert_eq!(camera.host, "192.0.2.50");
        assert_eq!(camera.rtsp_url, None);
        assert_eq!(password.as_deref(), Some("pw"));
    }

    #[test]
    fn manual_rtsp_url_is_played_directly() {
        let (camera, _) =
            camera_from_fields("x".into(), fields("rtsp://192.0.2.36:554/stream2")).unwrap();
        assert_eq!(camera.host, "192.0.2.36");
        assert_eq!(camera.rtsp_url.as_deref(), Some("rtsp://192.0.2.36:554/stream2"));
    }

    #[test]
    fn refuses_credentials_in_url() {
        assert!(camera_from_fields("x".into(), fields("rtsp://admin:pw@192.0.2.36/stream1")).is_err());
    }
}
