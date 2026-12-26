//! Main window: saved and discovered cameras on the left; on the right
//! either a grid of all cameras (substreams) or one camera (single view).

mod alerts;
mod audio_controls;
mod camera_dialog;
mod connect;
mod layout;
mod ptz_panel;
mod settings_window;
mod sidebar;
mod style;
mod theme;
mod tile;
mod view_dialog;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use anyhow::anyhow;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::camera::{Credentials, SavedCamera, StreamKind};
use crate::config::{self, Config};
use crate::discovery::DiscoveredDevice;
use crate::onvif::{self, CameraStreams, NotAuthorized};
use crate::secrets;
use crate::settings::Settings;
use crate::video::Player;
use alerts::Alerts;
use audio_controls::AudioControls;
use camera_dialog::{Fields, Handle, Options};
use connect::{ResolveError, StreamCache};
use layout::GridLayout;
use ptz_panel::PtzPanel;
use sidebar::{Event, Sidebar};
use theme::ThemeManager;
use tile::Tile;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Grid,
    Single,
}

const AUTH_PROBLEM: &str = "wrong user name or password";

/// Everything the window's callbacks share.
struct State {
    window: OnceCell<gtk::ApplicationWindow>,
    /// Single view plays the main stream (on) or the substream (off).
    main_stream: gtk::ToggleButton,
    /// Active in grid mode.
    grid_button: gtk::ToggleButton,
    /// Set while the code (not the user) changes `grid_button`.
    updating_grid_button: Cell<bool>,
    mode: Cell<Mode>,
    /// "grid", "video" (single view) or "message" (progress and errors).
    view: gtk::Stack,
    grid: gtk::Grid,
    tiles: RefCell<Vec<Tile>>,
    tiles_running: Cell<bool>,
    /// The grid page shown (from 0), and how many there are.
    grid_page: Cell<usize>,
    grid_pages: Cell<usize>,
    /// Columns of the grid as laid out, to find the slot under the pointer.
    grid_columns: Cell<usize>,
    /// The cameras on the page, when the grid has more than one page.
    paged: RefCell<Option<Vec<String>>>,
    /// ‹ page › in the status bar, shown for a grid of several pages.
    page_previous: gtk::Button,
    page_label: gtk::Label,
    page_next: gtk::Button,
    /// The camera last shown in single view.
    last_single: RefCell<Option<String>>,
    picture: gtk::Picture,
    message: Message,
    status: gtk::Label,
    /// Right end of the status bar: green when every camera plays.
    connection: gtk::Label,
    /// Current problems by camera id and lens, for the connection label.
    problems: RefCell<BTreeMap<(String, usize), String>>,
    theme: OnceCell<Rc<ThemeManager>>,
    /// Pan/tilt/zoom/focus over the single view, for cameras that have them.
    ptz: OnceCell<PtzPanel>,
    /// Status-bar pill showing or hiding `ptz`.
    controls_button: gtk::ToggleButton,
    /// Switches between the lenses of a camera with several.
    lens_button: gtk::Button,
    /// Saves the single view's frame as a PNG (Ctrl+S).
    snapshot_button: gtk::Button,
    /// Listen and Talk, for single-view cameras with audio.
    audio_controls: OnceCell<AudioControls>,
    /// Shows or hides the camera list, to give the video the whole window.
    sidebar_button: gtk::ToggleButton,
    settings: RefCell<Settings>,
    sidebar: OnceCell<Sidebar>,
    config: RefCell<Config>,
    /// Latest network scan.
    discovered: RefCell<Vec<DiscoveredDevice>>,
    /// The saved camera being shown.
    current: RefCell<Option<String>>,
    /// The menu bar and status bar, hidden in fullscreen.
    chrome: OnceCell<(gtk::Widget, gtk::Widget)>,
    player: RefCell<Option<Player>>,
    /// ONVIF answers per camera id, shared with the tiles.
    streams: StreamCache,
    /// Bumped on every connect, so late answers or frames from an earlier
    /// connection cannot change what is shown for a newer one.
    generation: Cell<u64>,
    alerts: OnceCell<Rc<Alerts>>,
    /// What cameras with alerts on currently detect, for their tiles.
    activity: RefCell<HashMap<String, alerts::Kind>>,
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
            .css_classes(["lookout-message-icon"])
            .build();
        let title = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["lookout-message-title"])
            .build();
        let detail = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .max_width_chars(70)
            .css_classes(["lookout-dim"])
            .build();
        let edit_login = gtk::Button::builder()
            .label("Edit login…")
            .halign(gtk::Align::Center)
            .css_classes(["lookout-pill"])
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
            eprintln!("lookout: {err:#}; moved it to {}", backup.display());
            (Config::default(), Some(format!("{err:#}. It was moved to {}.", backup.display())))
        }
    };

    let settings = Settings::load();
    let state = Rc::new(State {
        window: OnceCell::new(),
        main_stream: gtk::ToggleButton::builder()
            .label("Main stream")
            .active(settings.main_stream)
            .tooltip_text("Single view in full resolution. Off: the camera's low-resolution substream.")
            .css_classes(["lookout-pill"])
            .build(),
        grid_button: gtk::ToggleButton::builder()
            .label("Grid")
            .tooltip_text("All cameras (Ctrl+1, Escape). Off: one camera (Ctrl+2).")
            .css_classes(["lookout-pill"])
            .build(),
        updating_grid_button: Cell::new(false),
        mode: Cell::new(Mode::Grid),
        view: gtk::Stack::builder().hexpand(true).vexpand(true).css_classes(["lookout-view"]).build(),
        grid: gtk::Grid::builder()
            .row_homogeneous(true)
            .column_homogeneous(true)
            .row_spacing(2)
            .column_spacing(2)
            .css_classes(["lookout-grid"])
            .build(),
        tiles: RefCell::default(),
        tiles_running: Cell::new(false),
        grid_page: Cell::new(settings.grid_page),
        grid_pages: Cell::new(1),
        grid_columns: Cell::new(1),
        paged: RefCell::default(),
        page_previous: gtk::Button::builder()
            .icon_name("go-previous-symbolic")
            .tooltip_text("Previous page of cameras (Page Up)")
            .css_classes(["lookout-pill"])
            .visible(false)
            .build(),
        page_label: gtk::Label::builder().css_classes(["lookout-dim"]).visible(false).build(),
        page_next: gtk::Button::builder()
            .icon_name("go-next-symbolic")
            .tooltip_text("Next page of cameras (Page Down)")
            .css_classes(["lookout-pill"])
            .visible(false)
            .build(),
        last_single: RefCell::new(settings.camera.clone()),
        picture: gtk::Picture::builder().content_fit(gtk::ContentFit::Contain).build(),
        message: Message::new(),
        status: gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build(),
        sidebar: OnceCell::new(),
        config: RefCell::new(config),
        discovered: RefCell::default(),
        current: RefCell::default(),
        chrome: OnceCell::new(),
        player: RefCell::default(),
        streams: StreamCache::default(),
        generation: Cell::new(0),
        alerts: OnceCell::new(),
        activity: RefCell::default(),
        connection: gtk::Label::builder().margin_start(12).build(),
        problems: RefCell::default(),
        theme: OnceCell::new(),
        ptz: OnceCell::new(),
        audio_controls: OnceCell::new(),
        controls_button: gtk::ToggleButton::builder()
            .label("Controls")
            .active(settings.show_controls)
            .tooltip_text("Pan, tilt, zoom and focus")
            .css_classes(["lookout-pill"])
            .build(),
        lens_button: gtk::Button::builder()
            .tooltip_text("Show this camera's next lens")
            .css_classes(["lookout-pill"])
            .visible(false)
            .build(),
        snapshot_button: gtk::Button::builder()
            .icon_name("camera-photo-symbolic")
            .tooltip_text("Save a snapshot to Pictures/Lookout (Ctrl+S)")
            .css_classes(["lookout-pill"])
            .visible(false)
            .build(),
        sidebar_button: gtk::ToggleButton::builder()
            .label("Cameras")
            .tooltip_text("Show or hide the camera list (Ctrl+B)")
            .active(settings.show_sidebar)
            .css_classes(["lookout-pill"])
            .build(),
        settings: RefCell::new(settings),
    });
    let ptz = PtzPanel::new(&state.controls_button, {
        let state = Rc::downgrade(&state);
        Rc::new(move |id: &str, fingerprint: String| {
            if let Some(state) = state.upgrade() {
                state.remember_fingerprint(id, fingerprint);
            }
        })
    });
    let (listen_volume, talk_volume) = {
        let s = state.settings.borrow();
        (s.listen_volume, s.talk_volume)
    };
    let audio_controls = AudioControls::new(
        listen_volume,
        talk_volume,
        Box::new({
            let state = Rc::downgrade(&state);
            move |listen, talk| {
                if let Some(state) = state.upgrade() {
                    state.update_settings(|s| {
                        s.listen_volume = listen;
                        s.talk_volume = talk;
                    });
                }
            }
        }),
        Box::new({
            let state = Rc::downgrade(&state);
            move |message| {
                if let Some(state) = state.upgrade() {
                    state.status.set_label(message);
                }
            }
        }),
    );
    let _ = state.audio_controls.set(audio_controls);
    let video = gtk::Overlay::builder().child(&state.picture).build();
    video.add_overlay(&ptz.widget);
    let _ = state.ptz.set(ptz);
    state.view.add_named(&video, Some("video"));
    state.view.add_named(&state.message.widget, Some("message"));
    state.view.add_named(&state.grid, Some("grid"));
    connect_view_editing(&state);
    load_css();

    let theme = ThemeManager::new();
    theme.set_mode(&state.settings.borrow().theme);
    let _ = state.theme.set(theme);

    // Status bar: message, view pills, connection label.
    let status_bar = gtk::Box::builder().spacing(6).css_classes(["lookout-statusbar"]).build();
    status_bar.append(&state.sidebar_button);
    status_bar.append(&state.status);
    status_bar.append(&state.page_previous);
    status_bar.append(&state.page_label);
    status_bar.append(&state.page_next);
    status_bar.append(&state.grid_button);
    status_bar.append(&state.main_stream);
    status_bar.append(&state.lens_button);
    status_bar.append(&state.controls_button);
    status_bar.append(&state.snapshot_button);
    for widget in state.audio_controls.get().expect("set above").widgets() {
        status_bar.append(&widget);
    }
    status_bar.append(&state.connection);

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
        .end_child(&state.view)
        .resize_start_child(false)
        .shrink_start_child(false)
        .position(state.settings.borrow().sidebar_width)
        .build();
    // Hidden, the sidebar gives its width to the video; the paned keeps
    // its position for when it comes back.
    sidebar.widget.set_visible(state.sidebar_button.is_active());
    state.sidebar_button.connect_toggled({
        let state = Rc::downgrade(&state);
        move |button| {
            if let Some(state) = state.upgrade() {
                state.update_settings(|s| s.show_sidebar = button.is_active());
                state.update_chrome();
            }
        }
    });
    let _ = state.sidebar.set(sidebar);
    state.refresh_sidebar();

    // The canvas (always dark) is everything below the menu bar.
    let canvas =
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["lookout-canvas"]).build();
    paned.set_vexpand(true);
    canvas.append(&paned);
    canvas.append(&status_bar);
    let menu_bar = gtk::PopoverMenuBar::from_model(Some(&menu_model()));
    let _ = state.chrome.set((menu_bar.clone().upcast(), status_bar.clone().upcast()));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&menu_bar);
    content.append(&canvas);

    let (width, height, maximized) = {
        let s = state.settings.borrow();
        (s.window_width, s.window_height, s.window_maximized)
    };
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(APP_NAME)
        .default_width(width)
        .default_height(height)
        .maximized(maximized)
        .child(&content)
        .build();
    let _ = state.window.set(window.clone());
    // Fullscreen (F11, or the window manager's own) shows only the video.
    window.connect_fullscreened_notify({
        let state = Rc::downgrade(&state);
        move |window| {
            if let Some(state) = state.upgrade() {
                state.update_chrome();
                if let Some(action) = window.lookup_action("fullscreen") {
                    action.change_state(&window.is_fullscreen().to_variant());
                }
            }
        }
    });
    add_actions(&state, app);
    state.lens_button.connect_clicked({
        let state = Rc::downgrade(&state);
        move |_| {
            if let Some(state) = state.upgrade() {
                state.next_lens();
            }
        }
    });
    window.connect_close_request({
        let state = Rc::downgrade(&state);
        let paned = paned.clone();
        move |window| {
            if let Some(state) = state.upgrade() {
                let mut settings = state.settings.borrow_mut();
                if state.sidebar_button.is_active() {
                    settings.sidebar_width = paned.position();
                }
                settings.window_maximized = window.is_maximized();
                if !window.is_maximized() {
                    let (w, h) = window.default_size();
                    settings.window_width = w;
                    settings.window_height = h;
                }
                if let Err(err) = settings.save() {
                    eprintln!("lookout: {err:#}");
                }
            }
            glib::Propagation::Proceed
        }
    });

    let on_activity: alerts::ActivityCallback = {
        let state = Rc::downgrade(&state);
        Rc::new(move |id: &str, kind: Option<alerts::Kind>| {
            if let Some(state) = state.upgrade() {
                state.set_activity(id, kind);
            }
        })
    };
    let _ = state.alerts.set(Alerts::new(app, on_activity));
    // Clicking a notification opens that camera.
    let open_camera = gio::SimpleAction::new("open-camera", Some(glib::VariantTy::STRING));
    open_camera.connect_activate({
        let state = Rc::downgrade(&state);
        move |_, parameter| {
            let Some(state) = state.upgrade() else { return };
            if let Some(id) = parameter.and_then(|p| p.get::<String>()) {
                if state.camera(&id).is_some() {
                    state.show_single(&id);
                }
            }
            state.window().present();
        }
    });
    app.add_action(&open_camera);

    state.controls_button.connect_toggled({
        let state = Rc::downgrade(&state);
        move |button| {
            if let Some(state) = state.upgrade() {
                state.update_settings(|s| s.show_controls = button.is_active());
            }
        }
    });
    state.main_stream.connect_toggled({
        let state = state.clone();
        move |button| {
            state.update_settings(|s| s.main_stream = button.is_active());
            let current = state.current.borrow().clone();
            if let Some(id) = current {
                state.open(&id);
            }
        }
    });
    state.snapshot_button.connect_clicked({
        let state = Rc::downgrade(&state);
        move |_| {
            if let Some(state) = state.upgrade() {
                state.snapshot();
            }
        }
    });
    state.page_previous.connect_clicked({
        let state = Rc::downgrade(&state);
        move |_| {
            if let Some(state) = state.upgrade() {
                state.turn_page(-1);
            }
        }
    });
    state.page_next.connect_clicked({
        let state = Rc::downgrade(&state);
        move |_| {
            if let Some(state) = state.upgrade() {
                state.turn_page(1);
            }
        }
    });
    state.grid_button.connect_toggled({
        let state = state.clone();
        move |button| {
            if state.updating_grid_button.get() {
                return;
            }
            if button.is_active() {
                state.show_grid();
            } else {
                let last = state.last_single.borrow().clone();
                let id = last
                    .filter(|id| state.camera(id).is_some())
                    .or_else(|| state.config.borrow().cameras.first().map(|c| c.id.clone()));
                match id {
                    Some(id) => state.show_single(&id),
                    None => state.set_grid_button(true),
                }
            }
        }
    });
    // Escape, or double-clicking the single view, goes back to the grid.
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::CallbackAction::new({
            let state = Rc::downgrade(&state);
            // In fullscreen: single view back to the grid, then the grid
            // out of fullscreen.
            move |_, _| match state.upgrade() {
                Some(state) if state.mode.get() == Mode::Single => {
                    state.show_grid();
                    glib::Propagation::Stop
                }
                Some(state) if state.window().is_fullscreen() => {
                    state.window().unfullscreen();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        })),
    ));
    window.add_controller(escape);
    let double_click = gtk::GestureClick::new();
    double_click.connect_pressed({
        let state = Rc::downgrade(&state);
        move |_, presses, _, _| {
            if let Some(state) = state.upgrade().filter(|_| presses == 2) {
                state.show_grid();
            }
        }
    });
    state.picture.add_controller(double_click);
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
    // Otherwise the first sidebar row takes focus and looks selected.
    state.grid_button.grab_focus();

    // Back to how the window was left: the single view of the same camera,
    // or the grid. A camera given on the command line comes first. (Read
    // before building the grid, which switches to it and saves that.)
    let previous = {
        let settings = state.settings.borrow();
        (settings.view == "single").then(|| settings.camera.clone()).flatten()
    };
    let saved_view = state.settings.borrow().grid_view.clone();
    if saved_view.is_some_and(|id| state.config.borrow().view(&id).is_none()) {
        state.update_settings(|s| s.grid_view = None);
    }
    state.rebuild_grid(None);
    state.sync_layout_action();
    if let Some(problem) = config_problem {
        state.show(Look::Error, "Could not read the saved cameras", &problem);
    } else {
        match previous.filter(|id| initial.is_none() && state.camera(id).is_some()) {
            Some(id) => state.show_single(&id),
            None => state.show_grid(),
        }
    }

    // `lookout <URI>` plays it without saving; `lookout <IP>` opens Add.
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
        let active = self.settings.borrow().grid_view.clone();
        self.sidebar().set_views(&self.config.borrow().views, active.as_deref());
        self.sidebar().set_cameras(&self.config.borrow().cameras, &self.discovered.borrow());
        self.sidebar().select(self.current.borrow().as_deref());
    }

    /// Change and save the settings, if that changes anything (the file is
    /// small; saving at once means a crash loses nothing).
    fn update_settings(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.settings.borrow_mut();
        let before = settings.clone();
        change(&mut settings);
        if *settings != before {
            if let Err(err) = settings.save() {
                eprintln!("lookout: {err:#}");
            }
        }
    }

    /// Show (or clear) a camera's problem in the sidebar and the status bar.
    /// A grid tile's lens has a problem, or (None) plays.
    fn set_problem(self: &Rc<Self>, id: &str, lens: usize, problem: Option<&str>) {
        let key = (id.to_string(), lens);
        match problem {
            Some(p) => self.problems.borrow_mut().insert(key, p.to_string()),
            None => self.problems.borrow_mut().remove(&key),
        };
        self.problems_changed(id, problem.is_none());
    }

    /// The same for a camera as a whole, as the single view finds it.
    fn set_camera_problem(self: &Rc<Self>, id: &str, problem: Option<&str>) {
        self.problems.borrow_mut().retain(|(camera, _), _| camera != id);
        if let Some(p) = problem {
            let lens = self.camera(id).map_or(0, |c| c.lens);
            self.problems.borrow_mut().insert((id.to_string(), lens), p.to_string());
        }
        self.problems_changed(id, problem.is_none());
    }

    fn problems_changed(self: &Rc<Self>, id: &str, playing: bool) {
        if playing {
            // The camera answered ONVIF, so its name and lenses are known.
            self.adopt_name(id);
            self.adopt_lenses(id);
        }
        self.sidebar().set_problem(id, self.problem(id).as_deref());
        self.update_connection();
    }

    /// The first problem of any of the camera's lenses.
    fn problem(&self, id: &str) -> Option<String> {
        self.problems.borrow().iter().find(|((camera, _), _)| camera == id).map(|(_, p)| p.clone())
    }

    /// Remember how many lenses the camera reports; new ones get a tile.
    fn adopt_lenses(self: &Rc<Self>, id: &str) {
        let Some(lenses) = self.streams.borrow().get(id).map(|s| s.lenses().max(1)) else { return };
        let Some(camera) = self.camera(id).filter(|c| c.lenses != lenses) else { return };
        eprintln!("lookout: {} has {lenses} lens{}", camera.name, if lenses == 1 { "" } else { "es" });
        self.config.borrow_mut().upsert(SavedCamera { lenses, ..camera });
        self.save_config();
        // Not now: this may be running in a callback of a tile's player.
        let state = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(state) = state.upgrade() {
                state.rebuild_grid(None);
            }
        });
    }

    /// Take the name the camera reports for itself (Reolink: its video
    /// overlay text), unless the user named it in Lookout.
    fn adopt_name(&self, id: &str) {
        let Some(info) = self.streams.borrow().get(id).map(|s| s.info.clone()) else { return };
        let Some(reported) = info.name else { return };
        let Some(mut camera) = self.camera(id) else { return };
        let defaults: Vec<&str> =
            [Some(info.model.as_str()), info.hardware.as_deref()].into_iter().flatten().collect();
        let old_name = camera.name.clone();
        if !camera.adopt_name(&reported, &defaults) {
            return;
        }
        self.config.borrow_mut().upsert(camera.clone());
        self.save_config();
        if camera.name == old_name {
            return; // Only the remembered camera name changed.
        }
        eprintln!("lookout: {old_name} is now called {} (the name set on the camera)", camera.name);
        self.refresh_sidebar();
        for tile in self.tiles.borrow().iter().filter(|t| t.camera().id == id) {
            tile.set_camera(&camera);
        }
        if self.current.borrow().as_deref() == Some(id) {
            self.window().set_title(Some(&format!("{APP_NAME} — {}", camera.name)));
        }
        if let Some(alerts) = self.alerts.get() {
            alerts.sync(&self.config.borrow().cameras, None);
        }
    }

    /// "9 cameras OK" in green, or "2 of 9 cameras have problems" in red
    /// with the details in the tooltip.
    fn update_connection(&self) {
        let config = self.config.borrow();
        // A grid of several pages watches only the cameras on its page.
        let paged = self.paged.borrow();
        let watched: Vec<&SavedCamera> =
            config.cameras.iter().filter(|c| paged.as_ref().is_none_or(|ids| ids.contains(&c.id))).collect();
        let failing: Vec<String> =
            watched.iter().filter_map(|c| self.problem(&c.id).map(|p| format!("{}: {p}", c.name))).collect();
        let total = watched.len();
        let label = &self.connection;
        label.remove_css_class("lookout-good");
        label.remove_css_class("lookout-bad");
        if total == 0 {
            label.set_label("");
        } else if failing.is_empty() {
            label.set_label(&format!("● {total} camera{} OK", if total == 1 { "" } else { "s" }));
            label.add_css_class("lookout-good");
            label.set_tooltip_text(None);
        } else {
            label.set_label(&format!(
                "● {} of {total} camera{} {}",
                failing.len(),
                if total == 1 { "" } else { "s" },
                if failing.len() == 1 { "has a problem" } else { "have problems" }
            ));
            label.add_css_class("lookout-bad");
            label.set_tooltip_text(Some(&failing.join("\n")));
        }
    }

    fn camera(&self, id: &str) -> Option<SavedCamera> {
        self.config.borrow().get(id).cloned()
    }

    fn stream_kind(&self) -> StreamKind {
        if self.main_stream.is_active() {
            StreamKind::Main
        } else {
            StreamKind::Sub
        }
    }

    fn handle_event(self: &Rc<Self>, event: Event) {
        match event {
            Event::Open(id) => self.show_single(&id),
            Event::Add(device) => self.add_discovered(&device),
            Event::EditLogin(id) => self.edit_login(&id),
            Event::Settings(id) => self.open_settings(&id),
            Event::SetAlerts(id, on) => {
                let Some(camera) = self.camera(&id) else { return };
                self.config.borrow_mut().upsert(SavedCamera { alerts: on, ..camera });
                self.save_config();
                self.rebuild_grid(None);
                self.refresh_sidebar();
            }
            Event::Remove(id) => self.confirm_remove(&id),
            Event::ShowView(id) => self.show_view(id),
            Event::NewView => {
                let state = self.clone();
                view_dialog::show(self.window(), "New view", "Create", "", "2x2", move |name, size| {
                    let id = state.config.borrow_mut().add_view(&name, &size);
                    state.save_config();
                    state.show_view(Some(id));
                });
            }
            Event::EditView(id) => {
                let Some(view) = self.config.borrow().view(&id).cloned() else { return };
                let state = self.clone();
                view_dialog::show(
                    self.window(),
                    "View",
                    "Save",
                    &view.name,
                    &view.layout,
                    move |name, size| {
                        let slots = GridLayout::parse(&size).page(0, 0).slots();
                        if let Some(view) = state.config.borrow_mut().view_mut(&id) {
                            view.name = name;
                            view.set_layout(&size, slots);
                        }
                        state.save_config();
                        state.refresh_sidebar();
                        state.rebuild_grid(None);
                        state.sync_layout_action();
                    },
                );
            }
            Event::DeleteView(id) => self.confirm_delete_view(&id),
            Event::Move(id, before) => {
                if self.config.borrow_mut().move_before(&id, before.as_deref()) {
                    self.save_config();
                    self.refresh_sidebar();
                    // Tiles that keep their camera keep streaming.
                    self.rebuild_grid(None);
                    self.sidebar().highlight(&id);
                }
            }
            Event::Scanned(devices) => {
                let changed = self.config.borrow_mut().update_from_discovery(&devices);
                if changed {
                    // Some camera moved to a new IP: its cached URLs are stale.
                    self.streams.borrow_mut().clear();
                    self.save_config();
                    self.rebuild_grid(None);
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
                eprintln!("lookout: {err:#}");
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
    fn show_error(self: &Rc<Self>, id: Option<&str>, name: &str, error: &str) {
        eprintln!("lookout: {name}: {error}");
        if error == NotAuthorized.to_string() && id.is_some() {
            self.show(
                Look::LoginError,
                &format!("{name} refused the login"),
                "The saved user name or password is wrong for this camera.",
            );
            if let Some(id) = id {
                self.set_camera_problem(id, Some(AUTH_PROBLEM));
            }
        } else {
            self.show(Look::Error, &format!("Could not play {name}"), error);
        }
        self.status.set_label(&format!("Error: {name}: {error}"));
    }

    // ---- Playing ----

    /// Stop the current stream and start a new connection attempt.
    fn begin_connection(&self, current: Option<&str>) -> u64 {
        // New generation first, so the old player's callbacks ignore its
        // teardown; and drop it outside the borrow, because stopping a
        // pipeline can run those callbacks right away.
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let old = self.player.borrow_mut().take();
        drop(old);
        if let Some(ptz) = self.ptz.get() {
            ptz.disconnect();
        }
        if let Some(audio) = self.audio_controls.get() {
            audio.detach();
        }
        self.lens_button.set_visible(false);
        // Never leave another camera's frozen frame on screen.
        self.picture.set_paintable(None::<&gdk::Paintable>);
        *self.current.borrow_mut() = current.map(String::from);
        self.sidebar().select(current);
        generation
    }

    fn open(self: &Rc<Self>, id: &str) {
        let Some(camera) = self.camera(id) else { return };
        let generation = self.begin_connection(Some(id));
        *self.last_single.borrow_mut() = Some(id.to_string());
        self.window().set_title(Some(&format!("{APP_NAME} — {}", camera.name)));
        self.show(Look::Busy, &format!("Connecting to {}…", camera.name), "");

        let state = self.clone();
        let kind = self.stream_kind();
        glib::spawn_future_local(async move {
            let resolved = connect::resolve(&camera, kind, &state.streams).await;
            if state.generation.get() != generation {
                return; // The user picked something else meanwhile.
            }
            let (id, name) = (Some(camera.id.as_str()), camera.name.as_str());
            match resolved {
                Ok(r) => {
                    if let Some(ptz) = state.ptz.get() {
                        ptz.connect(&camera, r.credentials.clone());
                    }
                    state.update_lens_button(&camera);
                    state.play(&r.uri, &r.description, Some(r.credentials), id, name)
                }
                Err(ResolveError::NoPassword) => {
                    eprintln!("lookout: {name}: no password in the keyring");
                    state.set_camera_problem(&camera.id, Some("no saved password"));
                    state.show(
                        Look::LoginError,
                        &format!("No password saved for {name}"),
                        "It may have been deleted from the keyring.",
                    );
                }
                Err(ResolveError::NotAuthorized) => state.show_error(id, name, &NotAuthorized.to_string()),
                Err(ResolveError::Other(message)) => state.show_error(id, name, &message),
            }
        });
    }

    /// How many lenses `id` has, as it says now or else last said.
    fn lenses(&self, id: &str) -> usize {
        let reported = self.streams.borrow().get(id).map(CameraStreams::lenses);
        reported.or_else(|| self.camera(id).map(|c| c.lenses)).unwrap_or(1).max(1)
    }

    fn update_lens_button(&self, camera: &SavedCamera) {
        let lenses = self.lenses(&camera.id);
        self.lens_button.set_visible(lenses > 1);
        self.lens_button.set_label(&format!("Lens {} of {lenses}", camera.lens.min(lenses - 1) + 1));
    }

    /// Show the current camera's next lens.
    fn next_lens(self: &Rc<Self>) {
        let current = self.current.borrow().clone();
        let Some(camera) = current.and_then(|id| self.camera(&id)) else { return };
        self.set_lens(&camera.id, (camera.lens + 1) % self.lenses(&camera.id));
        self.open(&camera.id);
    }

    /// Choose the lens the single view shows.
    fn set_lens(&self, id: &str, lens: usize) {
        let Some(camera) = self.camera(id).filter(|c| c.lens != lens) else { return };
        self.config.borrow_mut().upsert(SavedCamera { lens, ..camera });
        self.save_config();
    }

    // ---- Grid and single view ----

    /// Show the menu bar, camera list and status bar, unless fullscreen.
    fn update_chrome(&self) {
        let full = self.window.get().is_some_and(|w| w.is_fullscreen());
        if let Some((menu_bar, status_bar)) = self.chrome.get() {
            menu_bar.set_visible(!full);
            status_bar.set_visible(!full);
        }
        if let Some(sidebar) = self.sidebar.get() {
            sidebar.widget.set_visible(!full && self.sidebar_button.is_active());
        }
    }

    /// Save the single view's current frame, at full resolution, as a PNG
    /// in Pictures/Lookout.
    fn snapshot(self: &Rc<Self>) {
        if self.mode.get() != Mode::Single {
            self.status.set_label("Open a camera to take a snapshot");
            return;
        }
        let frame = self.player.borrow().as_ref().and_then(|p| p.last_frame());
        let Some(frame) = frame else {
            self.status.set_label("No picture to save yet");
            return;
        };
        let name = self
            .current
            .borrow()
            .as_deref()
            .and_then(|id| self.camera(id))
            .map_or_else(|| APP_NAME.to_string(), |c| c.name);
        let path = snapshot_path(&name);
        let state = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let target = path.clone();
            let saved = gio::spawn_blocking(move || -> anyhow::Result<()> {
                let png = crate::video::encode_png(&frame)?;
                if let Some(dir) = target.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&target, png)?;
                Ok(())
            })
            .await;
            let Some(state) = state.upgrade() else { return };
            let shown = match glib::home_dir().to_str() {
                Some(home) => path.display().to_string().replacen(home, "~", 1),
                None => path.display().to_string(),
            };
            match saved {
                Ok(Ok(())) => {
                    eprintln!("lookout: snapshot saved to {}", path.display());
                    state.status.set_label(&format!("Snapshot saved to {shown}"));
                }
                Ok(Err(err)) => {
                    eprintln!("lookout: snapshot: {err:#}");
                    state.status.set_label(&format!("Could not save the snapshot: {err:#}"));
                }
                Err(_) => state.status.set_label("Could not save the snapshot"),
            }
        });
    }

    fn set_grid_button(&self, active: bool) {
        self.updating_grid_button.set(true);
        self.grid_button.set_active(active);
        self.updating_grid_button.set(false);
        // Main/sub only applies to the single view: tiles use substreams.
        self.main_stream.set_sensitive(!active);
        self.snapshot_button.set_visible(!active);
    }

    fn show_grid(self: &Rc<Self>) {
        self.begin_connection(None); // Stops the single view's stream.
        let custom = self.active_view();
        match &custom {
            Some(view) => self.window().set_title(Some(&format!("{} — {APP_NAME}", view.name))),
            None => self.window().set_title(Some(APP_NAME)),
        }
        self.mode.set(Mode::Grid);
        self.set_grid_button(true);
        self.update_settings(|s| s.view = "grid".into());
        // Cameras, not tiles: one with two lenses has two.
        let count = self.tiles.borrow().iter().map(|t| t.camera().id.clone()).collect::<HashSet<_>>().len();
        if let Some(view) = custom {
            self.view.set_visible_child_name("grid");
            let hint = if count == 0 {
                "drag cameras from the camera list into the grid".to_string()
            } else {
                format!(
                    "{count} camera{} · substreams · drag cameras in to change it",
                    if count == 1 { "" } else { "s" }
                )
            };
            self.status.set_label(&format!("{} · {hint}", view.name));
            self.update_page_controls();
            if !self.tiles_running.replace(true) {
                for tile in self.tiles.borrow().iter() {
                    tile.start();
                }
            }
            return;
        }
        if count == 0 {
            self.show(
                Look::Info,
                "No cameras yet",
                "Click a camera under \"On the network\" to add it, or use + to add one by address.",
            );
            return;
        }
        self.view.set_visible_child_name("grid");
        let total = self.config.borrow().cameras.len();
        let shown = if count == total {
            format!("{count} camera{}", if count == 1 { "" } else { "s" })
        } else {
            format!("{count} of {total} cameras")
        };
        self.status.set_label(&format!("{shown} · substreams · double-click a camera to open it"));
        self.update_page_controls();
        if !self.tiles_running.replace(true) {
            for tile in self.tiles.borrow().iter() {
                tile.start();
            }
        }
    }

    fn show_single(self: &Rc<Self>, id: &str) {
        // One full-resolution stream instead of all the substreams.
        if self.tiles_running.replace(false) {
            for tile in self.tiles.borrow().iter() {
                tile.stop();
            }
        }
        self.mode.set(Mode::Single);
        self.set_grid_button(false);
        self.update_page_controls();
        self.update_settings(|s| {
            s.view = "single".into();
            s.camera = Some(id.to_string());
        });
        self.open(id);
    }

    /// Go `step` pages forward (or back) in the grid, wrapping around.
    fn turn_page(self: &Rc<Self>, step: isize) {
        let pages = self.grid_pages.get();
        if pages <= 1 || self.mode.get() != Mode::Grid {
            return;
        }
        let page = (self.grid_page.get() as isize + step).rem_euclid(pages as isize) as usize;
        self.grid_page.set(page);
        self.rebuild_grid(None);
    }

    /// Change the grid layout ("auto", "1x2", ...): of the custom view
    /// shown, else of the all-cameras grid.
    fn set_grid_layout(self: &Rc<Self>, layout: &str) {
        if let Some(view) = self.active_view() {
            if layout != "auto" {
                let slots = GridLayout::parse(layout).page(0, 0).slots();
                if let Some(view) = self.config.borrow_mut().view_mut(&view.id) {
                    view.set_layout(layout, slots);
                }
                self.save_config();
                self.refresh_sidebar();
                self.rebuild_grid(None);
            }
            self.sync_layout_action();
            return;
        }
        self.update_settings(|s| s.grid_layout = layout.to_string());
        self.grid_page.set(0);
        self.rebuild_grid(None);
    }

    /// The custom view shown in the grid, if any.
    fn active_view(&self) -> Option<crate::config::View> {
        let id = self.settings.borrow().grid_view.clone()?;
        self.config.borrow().view(&id).cloned()
    }

    /// Show a custom view in the grid (None: all cameras).
    fn show_view(self: &Rc<Self>, id: Option<String>) {
        self.update_settings(|s| s.grid_view = id);
        self.refresh_sidebar();
        self.rebuild_grid(None);
        self.sync_layout_action();
        if self.mode.get() != Mode::Grid {
            self.show_grid();
        }
    }

    /// View ▸ Grid layout shows the layout of what the grid shows.
    fn sync_layout_action(&self) {
        let layout = match self.active_view() {
            Some(view) => view.layout,
            None => self.settings.borrow().grid_layout.clone(),
        };
        if let Some(action) = self.window().lookup_action("grid-layout") {
            action.change_state(&layout.to_variant());
        }
    }

    /// Change the custom view shown, then lay the grid out again.
    fn edit_view(self: &Rc<Self>, change: impl FnOnce(&mut crate::config::View)) {
        let Some(id) = self.settings.borrow().grid_view.clone() else { return };
        match self.config.borrow_mut().view_mut(&id) {
            Some(view) => change(view),
            None => return,
        }
        self.save_config();
        self.refresh_sidebar();
        self.rebuild_grid(None);
    }

    fn confirm_delete_view(self: &Rc<Self>, id: &str) {
        let Some(view) = self.config.borrow().view(id).cloned() else { return };
        let dialog = gtk::AlertDialog::builder()
            .modal(true)
            .message(format!("Delete the view {}?", view.name))
            .detail("Its cameras stay saved.")
            .buttons(["Cancel", "Delete"])
            .cancel_button(0)
            .default_button(0)
            .build();
        let state = self.clone();
        dialog.choose(Some(self.window()), None::<&gio::Cancellable>, move |choice| {
            if choice != Ok(1) || !state.config.borrow_mut().remove_view(&view.id) {
                return;
            }
            state.save_config();
            if state.settings.borrow().grid_view.as_deref() == Some(view.id.as_str()) {
                state.show_view(None);
            } else {
                state.refresh_sidebar();
            }
        });
    }

    /// The grid slot under (x, y) in the grid, and the widget filling it.
    fn slot_at(&self, x: f64, y: f64) -> Option<(usize, gtk::Widget)> {
        let mut widget = self.grid.pick(x, y, gtk::PickFlags::DEFAULT)?;
        while widget.parent().as_ref() != Some(self.grid.upcast_ref()) {
            widget = widget.parent()?;
        }
        let (column, row, _, _) = self.grid.query_child(&widget);
        Some((row as usize * self.grid_columns.get() + column as usize, widget))
    }

    fn clear_slot_marks(&self) {
        let mut child = self.grid.first_child();
        while let Some(widget) = child {
            widget.remove_css_class("lookout-drop-slot");
            child = widget.next_sibling();
        }
    }

    fn update_page_controls(&self) {
        let pages = self.grid_pages.get();
        let visible = pages > 1 && self.mode.get() == Mode::Grid;
        self.page_label.set_label(&format!("Page {} of {pages}", self.grid_page.get() + 1));
        for widget in [
            self.page_previous.upcast_ref::<gtk::Widget>(),
            self.page_label.upcast_ref(),
            self.page_next.upcast_ref(),
        ] {
            widget.set_visible(visible);
        }
    }

    /// Lay the tiles out again after the camera list changed. Tiles whose
    /// camera is unchanged keep playing; `restart` forces one to reconnect
    /// (e.g. after its login was edited).
    fn rebuild_grid(self: &Rc<Self>, restart: Option<&str>) {
        let cameras = self.config.borrow().cameras.clone();
        let mut old: Vec<Tile> = self.tiles.borrow_mut().drain(..).collect();
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        let custom = self.active_view();
        // What each slot shows; None is an empty slot.
        let (layout, page, slots): (GridLayout, layout::Page, Vec<Option<SavedCamera>>) = match &custom {
            Some(view) => {
                let layout = match GridLayout::parse(&view.layout) {
                    GridLayout::Auto => GridLayout::parse("2x2"),
                    fixed => fixed,
                };
                let page = layout.page(0, 0);
                let slots = (0..page.slots())
                    .map(|i| {
                        let (id, lens) = view.camera_at(i)?;
                        let camera = cameras.iter().find(|c| c.id == id && lens < c.lenses.max(1))?;
                        Some(SavedCamera { lens, ..camera.clone() })
                    })
                    .collect();
                (layout, page, slots)
            }
            None => {
                let layout = GridLayout::parse(&self.settings.borrow().grid_layout);
                let tiles: Vec<SavedCamera> = cameras.iter().flat_map(SavedCamera::each_lens).collect();
                let page = layout.page(tiles.len(), self.grid_page.get());
                self.grid_page.set(page.page);
                self.update_settings(|s| s.grid_page = page.page);
                let slots = tiles[page.cameras.clone()].iter().cloned().map(Some).collect();
                (layout, page, slots)
            }
        };
        self.grid_pages.set(page.pages);
        let columns = page.columns;
        self.grid_columns.set(columns);
        // Cameras off the page are no longer watched: forget their problems.
        let on_page: Vec<String> = slots.iter().flatten().map(|c| c.id.clone()).collect();
        // (Not set_problem(None), which also means the camera just played.)
        let shown: HashSet<(String, usize)> =
            slots.iter().flatten().map(|c| (c.id.clone(), c.lens)).collect();
        self.problems.borrow_mut().retain(|key, _| shown.contains(key));
        for camera in &cameras {
            self.sidebar().set_problem(&camera.id, self.problem(&camera.id).as_deref());
        }
        *self.paged.borrow_mut() = (page.pages > 1 || custom.is_some()).then_some(on_page);
        let mut tiles = Vec::with_capacity(slots.len());
        for (i, camera) in slots.into_iter().enumerate() {
            let Some(camera) = camera else {
                self.grid.attach(
                    &empty_slot(custom.is_some()),
                    (i % columns) as i32,
                    (i / columns) as i32,
                    1,
                    1,
                );
                continue;
            };
            let reusable = old.iter().position(|t| {
                let shown = t.camera();
                shown.same_connection(&camera)
                    && shown.lens == camera.lens
                    && Some(camera.id.as_str()) != restart
            });
            let tile = match reusable {
                Some(index) => {
                    let tile = old.swap_remove(index);
                    if *tile.camera() != camera {
                        tile.set_camera(&camera); // A new name: keep playing.
                    }
                    tile
                }
                None => {
                    let tile = self.new_tile(camera);
                    if self.tiles_running.get() {
                        tile.start();
                    }
                    tile
                }
            };
            self.grid.attach(&tile.widget, (i % columns) as i32, (i / columns) as i32, 1, 1);
            tiles.push(tile);
        }
        // A fixed layout keeps its shape: empty slots stay empty.
        if layout != GridLayout::Auto && custom.is_none() {
            for i in tiles.len()..page.slots() {
                self.grid.attach(&empty_slot(false), (i % columns) as i32, (i / columns) as i32, 1, 1);
            }
        }
        self.update_page_controls();
        self.update_connection();
        drop(old); // Removed or changed cameras: dropping a tile stops it.
        *self.tiles.borrow_mut() = tiles;
        let cameras = self.config.borrow().cameras.clone();
        if let Some(alerts) = self.alerts.get() {
            alerts.sync(&cameras, restart);
        }
        if self.mode.get() == Mode::Grid {
            self.show_grid();
        }
    }

    fn new_tile(self: &Rc<Self>, camera: SavedCamera) -> Tile {
        let on_problem = {
            let state = Rc::downgrade(self);
            Rc::new(move |id: &str, lens: usize, problem: Option<&str>| {
                if let Some(state) = state.upgrade() {
                    state.set_problem(id, lens, problem);
                }
            })
        };
        let on_open = {
            let state = Rc::downgrade(self);
            Rc::new(move |id: &str, lens: usize| {
                if let Some(state) = state.upgrade() {
                    state.set_lens(id, lens);
                    state.show_single(id);
                }
            })
        };
        let activity = self.activity.borrow().get(&camera.id).copied();
        let tile = Tile::new(camera, self.streams.clone(), on_problem, on_open);
        tile.set_activity(activity.map(alerts::Kind::label));
        tile
    }

    fn set_activity(&self, id: &str, kind: Option<alerts::Kind>) {
        match kind {
            Some(kind) => self.activity.borrow_mut().insert(id.to_string(), kind),
            None => self.activity.borrow_mut().remove(id),
        };
        for tile in self.tiles.borrow().iter().filter(|t| t.camera().id == id) {
            tile.set_activity(kind.map(alerts::Kind::label));
        }
    }

    /// Play a URI given on the command line, without saving it.
    fn play_unsaved(self: &Rc<Self>, uri: &str) {
        self.begin_connection(None);
        self.play(uri, uri, None, None, uri);
    }

    /// Start playing `uri`. `description` goes in the status line once the
    /// first frame arrives.
    fn play(
        self: &Rc<Self>,
        uri: &str,
        description: &str,
        credentials: Option<Credentials>,
        id: Option<&str>,
        name: &str,
    ) {
        let generation = self.generation.get();
        self.show(Look::Busy, &format!("Connecting to {name}…"), "");

        let (id, name) = (id.map(String::from), name.to_string());
        if uri.starts_with("rtsp://") || uri.starts_with("rtsps://") {
            self.probe_talking(uri, credentials.clone(), &name);
        }
        let result = Player::new(uri, credentials, true).and_then(|mut p| {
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
                // try_borrow: the player may be being replaced right now.
                let decoder =
                    state.player.try_borrow().ok().and_then(|p| p.as_ref().and_then(|p| p.decoder()));
                match &decoder {
                    Some(d) => {
                        log_decoder(&name, d);
                        state.status.set_label(&format!("Playing {description} · {}", d.kind()));
                    }
                    None => state.status.set_label(&format!("Playing {description}")),
                }
                if let Some(id) = &id {
                    state.set_camera_problem(id, None);
                }
                state.offer_listening();
                // The audio track may come up after the first frame: look again.
                let weak = Rc::downgrade(&state);
                glib::timeout_add_seconds_local_once(3, move || {
                    if let Some(state) = weak.upgrade().filter(|s| s.generation.get() == generation) {
                        state.offer_listening();
                    }
                });
            }
        });
        self.picture.set_paintable(Some(&player.paintable));
        let old = self.player.borrow_mut().replace(player);
        drop(old);
    }

    /// Show Listen if the playing stream has audio.
    fn offer_listening(&self) {
        // try_borrow: the player may be being replaced right now.
        let audio = self.player.try_borrow().ok().and_then(|p| p.as_ref().and_then(|p| p.audio.clone()));
        if let (Some(audio), Some(controls)) = (audio, self.audio_controls.get()) {
            controls.offer_listening(audio);
        }
    }

    /// Show Talk if the camera at `uri` has an audio back-channel.
    fn probe_talking(self: &Rc<Self>, uri: &str, credentials: Option<Credentials>, name: &str) {
        let generation = self.generation.get();
        let (state, uri, name) = (Rc::downgrade(self), uri.to_string(), name.to_string());
        glib::spawn_future_local(async move {
            // The doorbell refuses connections beyond a few at a time:
            // a failed probe is tried again.
            for attempt in 1..=3 {
                let result = crate::audio::probe_backchannel(&uri, credentials.clone()).await;
                let Some(state) = state.upgrade().filter(|s| s.generation.get() == generation) else {
                    return;
                };
                match result {
                    Ok(Some(format)) => {
                        if let Some(controls) = state.audio_controls.get() {
                            let target = audio_controls::TalkTarget { uri, credentials, format };
                            controls.offer_talking(&name, target);
                        }
                        return;
                    }
                    Ok(None) => return, // No back-channel.
                    Err(err) => {
                        eprintln!("lookout: {name}: checking for two-way audio failed ({attempt}/3): {err:#}")
                    }
                }
                drop(state);
                glib::timeout_future_seconds(5).await;
            }
        });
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
                tls_fingerprint: None,
                alerts: false,
                camera_name: None,
                lens: 0,
                lenses: 1,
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
            note: Some(
                "Enter the camera's IP address, or a full rtsp:// stream URL for cameras without ONVIF.",
            ),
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
                Ok((mut updated, password)) => {
                    // Same host: keep its remembered certificate.
                    if updated.host == camera.host {
                        updated.tls_fingerprint = camera.tls_fingerprint.clone();
                        updated.lens = camera.lens;
                        updated.lenses = camera.lenses;
                    }
                    updated.alerts = camera.alerts;
                    updated.camera_name = camera.camera_name.clone();
                    state.save_camera(updated, password, handle)
                }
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
            state.set_camera_problem(&camera.id, None);
            state.refresh_sidebar();
            handle.close();
            state.show_single(&camera.id);
            state.rebuild_grid(Some(&camera.id));
        });
    }

    /// Trust on first use: remember a camera's HTTPS certificate, so a
    /// different one is refused later.
    fn remember_fingerprint(&self, id: &str, fingerprint: String) {
        let Some(camera) = self.camera(id) else { return };
        if camera.tls_fingerprint.is_some() {
            return; // Never replace a pinned certificate silently.
        }
        self.config.borrow_mut().upsert(SavedCamera { tls_fingerprint: Some(fingerprint), ..camera });
        self.save_config();
    }

    fn open_settings(self: &Rc<Self>, id: &str) {
        let Some(camera) = self.camera(id) else { return };
        let on_fingerprint = {
            let state = Rc::downgrade(self);
            move |id: &str, fingerprint: String| {
                if let Some(state) = state.upgrade() {
                    state.remember_fingerprint(id, fingerprint);
                }
            }
        };
        let on_applied = {
            let state = Rc::downgrade(self);
            move |id: &str, applied: settings_window::Applied| {
                let Some(state) = state.upgrade() else { return };
                if applied.encoding_changed {
                    // The camera restarted its streams with new parameters.
                    state.streams.borrow_mut().remove(id);
                    state.reconnect(id);
                }
            }
        };
        settings_window::show(self.window(), camera, on_fingerprint, on_applied);
    }

    /// Main ▸ Reconnect: ask the cameras again for their streams and
    /// reconnect everything shown.
    fn reconnect_all(self: &Rc<Self>) {
        self.streams.borrow_mut().clear();
        if self.mode.get() == Mode::Single {
            let current = self.current.borrow().clone();
            if let Some(id) = current {
                self.open(&id);
            }
        } else if self.tiles_running.get() {
            for tile in self.tiles.borrow().iter() {
                tile.start();
            }
        }
    }

    fn show_about(&self) {
        gtk::AboutDialog::builder()
            .transient_for(self.window())
            .modal(true)
            .program_name(APP_NAME)
            .version(env!("CARGO_PKG_VERSION"))
            .comments(
                "Live view, motion alerts and settings for IP cameras on Linux: \
                 Reolink cameras and doorbells, and other ONVIF cameras.",
            )
            .logo_icon_name(crate::APP_ID)
            .license_type(gtk::License::MitX11)
            .build()
            .present();
    }

    /// Reconnect a camera wherever it is shown.
    fn reconnect(self: &Rc<Self>, id: &str) {
        if self.mode.get() == Mode::Single && self.current.borrow().as_deref() == Some(id) {
            self.open(id);
        }
        if self.tiles_running.get() {
            for tile in self.tiles.borrow().iter().filter(|t| t.camera().id == id) {
                tile.start();
            }
        }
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
        self.set_camera_problem(id, None);
        let id_owned = id.to_string();
        glib::spawn_future_local(async move {
            if let Ok(Err(err)) = gio::spawn_blocking(move || secrets::clear(&id_owned)).await {
                eprintln!("lookout: {err:#}");
            }
        });
        self.refresh_sidebar();
        if self.current.borrow().as_deref() == Some(id) {
            // Its single view is gone: go back to the grid.
            self.mode.set(Mode::Grid);
        }
        self.rebuild_grid(None);
    }
}

/// What a tile dragged out of a custom view carries: its slot.
const SLOT_DRAG: &str = "lookout-slot:";

/// An empty grid slot; in a custom view it asks for a camera.
fn empty_slot(custom: bool) -> gtk::Widget {
    let slot = gtk::Box::builder().css_classes(["lookout-tile"]).hexpand(true).vexpand(true).build();
    if custom {
        slot.append(
            &gtk::Label::builder()
                .label("Drag a camera here")
                .hexpand(true)
                .vexpand(true)
                .css_classes(["lookout-dim"])
                .build(),
        );
    }
    slot.upcast()
}

/// Custom views are filled by dragging: cameras from the sidebar onto a
/// slot, or a tile onto another slot (they swap). Right-click a tile to take
/// it out of the view.
fn connect_view_editing(state: &Rc<State>) {
    let drop = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::MOVE);
    drop.connect_motion({
        let state = Rc::downgrade(state);
        move |_, x, y| {
            let Some(state) = state.upgrade() else { return gdk::DragAction::empty() };
            state.clear_slot_marks();
            if state.active_view().is_none() {
                return gdk::DragAction::empty();
            }
            match state.slot_at(x, y) {
                Some((_, widget)) => {
                    widget.add_css_class("lookout-drop-slot");
                    gdk::DragAction::MOVE
                }
                None => gdk::DragAction::empty(),
            }
        }
    });
    drop.connect_leave({
        let state = Rc::downgrade(state);
        move |_| {
            if let Some(state) = state.upgrade() {
                state.clear_slot_marks();
            }
        }
    });
    drop.connect_drop({
        let state = Rc::downgrade(state);
        move |_, value, x, y| {
            let (Some(state), Ok(text)) = (state.upgrade(), value.get::<String>()) else { return false };
            state.clear_slot_marks();
            let Some((slot, _)) = state.slot_at(x, y).filter(|_| state.active_view().is_some()) else {
                return false;
            };
            // After the drop is done: laying the grid out removes its widgets.
            let weak = Rc::downgrade(&state);
            glib::idle_add_local_once(move || {
                let Some(state) = weak.upgrade() else { return };
                match text.strip_prefix(SLOT_DRAG).and_then(|from| from.parse::<usize>().ok()) {
                    Some(from) => state.edit_view(|view| view.swap(from, slot)),
                    None => {
                        if let Some(camera) = state.camera(&text) {
                            state.edit_view(|view| view.place_camera(slot, &camera.id, camera.lenses));
                        }
                    }
                }
            });
            true
        }
    });
    state.grid.add_controller(drop);

    let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
    let dragged: Rc<RefCell<Option<gtk::Widget>>> = Rc::default();
    drag.connect_prepare({
        let (state, dragged) = (Rc::downgrade(state), dragged.clone());
        move |source, x, y| {
            let state = state.upgrade()?;
            let view = state.active_view()?;
            let (slot, widget) = state.slot_at(x, y)?;
            view.camera_at(slot)?;
            let bounds = widget.compute_bounds(&state.grid)?;
            source.set_icon(
                Some(&gtk::WidgetPaintable::new(Some(&widget))),
                (x - bounds.x() as f64) as i32,
                (y - bounds.y() as f64) as i32,
            );
            widget.add_css_class("lookout-dragging");
            *dragged.borrow_mut() = Some(widget);
            Some(gdk::ContentProvider::for_value(&format!("{SLOT_DRAG}{slot}").to_value()))
        }
    });
    drag.connect_drag_end(move |_, _, _| {
        if let Some(widget) = dragged.borrow_mut().take() {
            widget.remove_css_class("lookout-dragging");
        }
    });
    state.grid.add_controller(drag);

    let right_click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
    right_click.connect_pressed({
        let state = Rc::downgrade(state);
        move |_, _, x, y| {
            let Some(state) = state.upgrade() else { return };
            let Some(view) = state.active_view() else { return };
            let Some((slot, _)) = state.slot_at(x, y) else { return };
            if view.camera_at(slot).is_none() {
                return;
            }
            let remove = gtk::Button::builder().label("Remove from view").css_classes(["flat"]).build();
            let popover = gtk::Popover::builder()
                .child(&remove)
                .has_arrow(true)
                .pointing_to(&gdk::Rectangle::new(x as i32, y as i32, 1, 1))
                .build();
            popover.set_parent(&state.grid);
            popover.connect_closed(|popover| {
                // Unparent after the close animation's signal handlers ran.
                let popover = popover.clone();
                glib::idle_add_local_once(move || popover.unparent());
            });
            remove.connect_clicked({
                let (state, popover) = (Rc::downgrade(&state), popover.clone());
                move |_| {
                    popover.popdown();
                    let weak = state.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(state) = weak.upgrade() {
                            state.edit_view(|view| view.clear(slot));
                        }
                    });
                }
            });
            popover.popup();
        }
    });
    state.grid.add_controller(right_click);
}

/// Pictures/Lookout/<camera> <date> <time>.png
fn snapshot_path(camera: &str) -> std::path::PathBuf {
    let pictures = glib::user_special_dir(glib::UserDirectory::Pictures)
        .unwrap_or_else(|| glib::home_dir().join("Pictures"));
    let when = glib::DateTime::now_local()
        .and_then(|now| now.format("%Y-%m-%d %H-%M-%S"))
        .map_or_else(|_| "snapshot".to_string(), |s| s.to_string());
    pictures.join("Lookout").join(format!("{} {when}.png", file_name_safe(camera)))
}

/// A camera name usable in a file name: no path separators or controls.
fn file_name_safe(name: &str) -> String {
    let safe: String =
        name.chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '-' } else { c }).collect();
    match safe.trim().trim_start_matches('.') {
        "" => APP_NAME.to_string(),
        trimmed => trimmed.to_string(),
    }
}

const APP_NAME: &str = "Lookout";

/// Main / View / Help.
fn menu_model() -> gio::Menu {
    let main = gio::Menu::new();
    let cameras = gio::Menu::new();
    cameras.append(Some("_Add camera…"), Some("win.add-camera"));
    cameras.append(Some("_Scan network"), Some("win.scan"));
    cameras.append(Some("_Reconnect"), Some("win.reconnect"));
    main.append_section(None, &cameras);
    let quit = gio::Menu::new();
    quit.append(Some("_Quit"), Some("app.quit"));
    main.append_section(None, &quit);

    let view = gio::Menu::new();
    let layouts = gio::Menu::new();
    layouts.append(Some("_Grid"), Some("win.view-grid"));
    layouts.append(Some("_Single camera"), Some("win.view-single"));
    layouts.append(Some("Save _snapshot"), Some("win.snapshot"));
    let grid_layouts = gio::Menu::new();
    for (value, label) in layout::LAYOUTS {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("win.grid-layout"), Some(&value.to_variant()));
        grid_layouts.append_item(&item);
    }
    layouts.append_submenu(Some("Grid _layout"), &grid_layouts);
    view.append_section(None, &layouts);
    let stream = gio::Menu::new();
    stream.append(Some("_Camera list"), Some("win.show-sidebar"));
    stream.append(Some("_Fullscreen"), Some("win.fullscreen"));
    stream.append(Some("_Main stream in single view"), Some("win.main-stream"));
    view.append_section(None, &stream);
    let themes = gio::Menu::new();
    for (mode, label) in theme::THEMES {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("win.theme"), Some(&mode.to_variant()));
        themes.append_item(&item);
    }
    let theme_section = gio::Menu::new();
    theme_section.append_submenu(Some("T_heme"), &themes);
    view.append_section(None, &theme_section);

    let help = gio::Menu::new();
    help.append(Some("_About Lookout"), Some("win.about"));

    let bar = gio::Menu::new();
    bar.append_submenu(Some("_Main"), &main);
    bar.append_submenu(Some("_View"), &view);
    bar.append_submenu(Some("_Help"), &help);
    bar
}

fn add_actions(state: &Rc<State>, app: &gtk::Application) {
    let window = state.window();
    let simple = |name: &str, run: fn(&Rc<State>)| {
        let action = gio::SimpleAction::new(name, None);
        let state = Rc::downgrade(state);
        action.connect_activate(move |_, _| {
            if let Some(state) = state.upgrade() {
                run(&state);
            }
        });
        window.add_action(&action);
    };
    simple("add-camera", |s| s.add_manual(None));
    simple("snapshot", |s| s.snapshot());
    let fullscreen = gio::SimpleAction::new_stateful("fullscreen", None, &false.to_variant());
    fullscreen.connect_activate({
        let window = window.clone();
        move |_, _| {
            if window.is_fullscreen() {
                window.unfullscreen();
            } else {
                window.fullscreen();
            }
        }
    });
    window.add_action(&fullscreen);
    simple("scan", |s| s.sidebar().scan());
    simple("reconnect", |s| s.reconnect_all());
    simple("view-grid", |s| s.show_grid());
    simple("view-single", |s| s.grid_button.set_active(false));
    simple("grid-next-page", |s| s.turn_page(1));
    simple("grid-previous-page", |s| s.turn_page(-1));
    simple("about", |s| s.show_about());

    // The pill in the status bar and the menu item show the same state.
    let main_stream = gio::PropertyAction::new("main-stream", &state.main_stream, "active");
    window.add_action(&main_stream);
    let sidebar = gio::PropertyAction::new("show-sidebar", &state.sidebar_button, "active");
    window.add_action(&sidebar);

    let theme = gio::SimpleAction::new_stateful(
        "theme",
        Some(glib::VariantTy::STRING),
        &state.settings.borrow().theme.to_variant(),
    );
    theme.connect_activate({
        let state = Rc::downgrade(state);
        move |action, value| {
            let (Some(state), Some(mode)) = (state.upgrade(), value.and_then(|v| v.get::<String>())) else {
                return;
            };
            action.set_state(&mode.to_variant());
            state.theme.get().expect("theme is set at startup").set_mode(&mode);
            let mut settings = state.settings.borrow_mut();
            settings.theme = mode;
            if let Err(err) = settings.save() {
                eprintln!("lookout: {err:#}");
            }
        }
    });
    window.add_action(&theme);

    let grid_layout = gio::SimpleAction::new_stateful(
        "grid-layout",
        Some(glib::VariantTy::STRING),
        &state.settings.borrow().grid_layout.to_variant(),
    );
    grid_layout.connect_activate({
        let state = Rc::downgrade(state);
        move |action, value| {
            let (Some(state), Some(layout)) = (state.upgrade(), value.and_then(|v| v.get::<String>())) else {
                return;
            };
            action.set_state(&layout.to_variant());
            state.set_grid_layout(&layout);
        }
    });
    window.add_action(&grid_layout);

    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate({
        let window = window.clone();
        move |_, _| window.close()
    });
    app.add_action(&quit);

    for (action, keys) in [
        ("app.quit", &["<Control>q"][..]),
        ("win.add-camera", &["<Control>n"]),
        ("win.reconnect", &["<Control><Shift>r"]),
        ("win.view-grid", &["<Control>1"]),
        ("win.view-single", &["<Control>2"]),
        ("win.grid-next-page", &["Page_Down"]),
        ("win.grid-previous-page", &["Page_Up"]),
        ("win.show-sidebar", &["<Control>b"]),
        ("win.snapshot", &["<Control>s"]),
        ("win.fullscreen", &["F11"]),
    ] {
        app.set_accels_for_action(action, keys);
    }
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&style::css());
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// Runs off the main thread. Returns the camera's streams when ONVIF
/// answered (None when it is not used or not reachable).
fn check_and_store_login(
    camera: &SavedCamera,
    password: Option<String>,
) -> anyhow::Result<Option<CameraStreams>> {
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
                eprintln!("lookout: {}: could not check the login over ONVIF: {err:#}", camera.name);
                None
            }
        }
    };
    let label = format!("Lookout camera: {} ({})", camera.name, camera.host);
    secrets::store(&camera.id, &label, &credentials.password)?;
    Ok(streams)
}

/// Build a camera from the manual Add/Edit fields.
fn camera_from_fields(id: String, fields: Fields) -> Result<(SavedCamera, Option<String>), String> {
    let password = (!fields.password.is_empty()).then_some(fields.password);
    let (host, rtsp_url) = if fields.address.contains("://") {
        let authority =
            fields.address.split("://").nth(1).and_then(|rest| rest.split('/').next()).unwrap_or_default();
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
        tls_fingerprint: None,
        alerts: false,
        camera_name: None,
        lens: 0,
        lenses: 1,
    };
    Ok((camera, password))
}

/// Log which decoder a stream got, so hardware decoding is easy to check.
pub(crate) fn log_decoder(camera: &str, decoder: &crate::video::DecoderInfo) {
    eprintln!(
        "lookout: {camera}: decoding with {} ({}), frames reach GTK in {}",
        decoder.element,
        decoder.kind(),
        decoder.memory
    );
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
    fn snapshot_names_are_safe_file_names() {
        assert_eq!(file_name_safe("Front door"), "Front door");
        assert_eq!(file_name_safe("a/b\\c"), "a-b-c");
        assert_eq!(file_name_safe("../x"), "-x");
        assert_eq!(file_name_safe(" .. "), "Lookout");
        let path = snapshot_path("Back/Yard");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("Back-Yard 20") && name.ends_with(".png"), "{name}");
        assert_eq!(path.parent().unwrap().file_name().unwrap(), "Lookout");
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
        let (camera, _) = camera_from_fields("x".into(), fields("rtsp://192.0.2.36:554/stream2")).unwrap();
        assert_eq!(camera.host, "192.0.2.36");
        assert_eq!(camera.rtsp_url.as_deref(), Some("rtsp://192.0.2.36:554/stream2"));
    }

    #[test]
    fn refuses_credentials_in_url() {
        assert!(camera_from_fields("x".into(), fields("rtsp://admin:pw@192.0.2.36/stream1")).is_err());
    }
}
