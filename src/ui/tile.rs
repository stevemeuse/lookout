//! One camera in the grid: its substream, its name, and a status overlay.
//! A tile reconnects by itself when its stream fails, with a growing delay,
//! except when the camera refused the login (retrying cannot fix that).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::camera::{SavedCamera, StreamKind};
use crate::onvif::NotAuthorized;
use crate::video::Player;

use super::connect::{self, ResolveError, StreamCache};

const FIRST_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(60);

/// Reports a lens's problem (None: it is playing) to the window: camera id,
/// lens, problem.
pub type ProblemCallback = Rc<dyn Fn(&str, usize, Option<&str>)>;
/// Called with the camera id and lens when the tile is double-clicked.
pub type OpenCallback = Rc<dyn Fn(&str, usize)>;

pub struct Tile {
    pub widget: gtk::Overlay,
    inner: Rc<Inner>,
}

struct Inner {
    camera: RefCell<SavedCamera>,
    name_label: gtk::Label,
    picture: gtk::Picture,
    status: gtk::Box,
    spinner: gtk::Spinner,
    status_label: gtk::Label,
    /// Shows what the camera detects (motion, person, ...), if alerts are on.
    activity: gtk::Label,
    player: RefCell<Option<Player>>,
    /// Bumped on every start/stop, so callbacks from an older attempt are ignored.
    generation: Cell<u64>,
    retry: RefCell<Option<glib::SourceId>>,
    /// Failures in a row, for the retry delay.
    failures: Cell<u32>,
    cache: StreamCache,
    on_problem: ProblemCallback,
}

impl Tile {
    pub fn new(
        camera: SavedCamera,
        cache: StreamCache,
        on_problem: ProblemCallback,
        on_open: OpenCallback,
    ) -> Self {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .css_classes(["lookout-tile"])
            .build();
        let name = gtk::Label::builder()
            .label(camera.tile_name().to_uppercase())
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["lookout-tile-name", "lookout-panel", "lookout-label"])
            .build();
        let spinner = gtk::Spinner::new();
        let status_label =
            gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).max_width_chars(40).build();
        let status = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["lookout-tile-status", "lookout-panel"])
            .build();
        status.append(&spinner);
        status.append(&status_label);

        let widget = gtk::Overlay::builder()
            .child(&picture)
            .hexpand(true)
            .vexpand(true)
            .tooltip_text(format!("{} ({}). Double-click to open.", camera.tile_name(), camera.host))
            .build();
        let activity = gtk::Label::builder()
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .visible(false)
            .css_classes(["lookout-tile-activity"])
            .build();
        widget.add_overlay(&activity);
        widget.add_overlay(&status);
        widget.add_overlay(&name);

        let click = gtk::GestureClick::new();
        let (id, lens) = (camera.id.clone(), camera.lens);
        click.connect_pressed(move |_, presses, _, _| {
            if presses == 2 {
                on_open(&id, lens);
            }
        });
        widget.add_controller(click);

        let inner = Rc::new(Inner {
            camera: RefCell::new(camera),
            name_label: name.clone(),
            picture,
            status,
            spinner,
            status_label,
            activity,
            player: RefCell::default(),
            generation: Cell::new(0),
            retry: RefCell::default(),
            failures: Cell::new(0),
            cache,
            on_problem,
        });
        inner.set_status(false, "Not connected");
        Self { widget, inner }
    }

    pub fn camera(&self) -> std::cell::Ref<'_, SavedCamera> {
        self.inner.camera.borrow()
    }

    /// The camera was renamed: show the new name, keep playing this lens.
    pub fn set_camera(&self, camera: &SavedCamera) {
        let camera = SavedCamera { lens: self.camera().lens, ..camera.clone() };
        self.inner.name_label.set_label(&camera.tile_name().to_uppercase());
        self.widget.set_tooltip_text(Some(&format!(
            "{} ({}). Double-click to open.",
            camera.tile_name(),
            camera.host
        )));
        *self.inner.camera.borrow_mut() = camera;
    }

    pub fn start(&self) {
        self.inner.failures.set(0);
        Inner::start(&self.inner);
    }

    /// Show what the camera currently detects, or nothing.
    pub fn set_activity(&self, text: Option<&str>) {
        let label = &self.inner.activity;
        label.set_label(text.unwrap_or_default());
        label.set_visible(text.is_some());
        if text.is_some() {
            self.widget.add_css_class("lookout-tile-alert");
        } else {
            self.widget.remove_css_class("lookout-tile-alert");
        }
    }

    pub fn stop(&self) {
        self.inner.stop();
        self.inner.set_status(false, "Not connected");
    }
}

impl Drop for Tile {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

impl Inner {
    fn set_status(&self, busy: bool, text: &str) {
        self.spinner.set_visible(busy);
        self.spinner.set_spinning(busy);
        self.status_label.set_label(text);
        self.status.set_visible(true);
    }

    /// Stop playing and cancel any pending retry.
    fn stop(&self) {
        self.generation.set(self.generation.get() + 1);
        if let Some(source) = self.retry.borrow_mut().take() {
            source.remove();
        }
        // Drop the pipeline outside any callback it may be running.
        if let Some(player) = self.player.borrow_mut().take() {
            glib::idle_add_local_once(move || drop(player));
        }
        self.picture.set_paintable(None::<&gdk::Paintable>);
    }

    fn start(self: &Rc<Self>) {
        self.stop();
        let generation = self.generation.get();
        self.set_status(true, "Connecting…");

        let inner = self.clone();
        glib::spawn_future_local(async move {
            let camera = inner.camera.borrow().clone();
            let resolved = connect::resolve(&camera, StreamKind::Sub, &inner.cache).await;
            if inner.generation.get() != generation {
                return;
            }
            match resolved {
                Ok(resolved) => inner.play(resolved, generation),
                Err(err) => inner.fail(err),
            }
        });
    }

    fn play(self: &Rc<Self>, resolved: connect::Resolved, generation: u64) {
        let weak = Rc::downgrade(self);
        let result = Player::new(&resolved.uri, Some(resolved.credentials), false).and_then(|mut p| {
            let weak = weak.clone();
            p.play(move |message| {
                if let Some(inner) = weak.upgrade().filter(|i| i.generation.get() == generation) {
                    let err = if message == NotAuthorized.to_string() {
                        ResolveError::NotAuthorized
                    } else {
                        ResolveError::Other(message)
                    };
                    inner.fail(err);
                }
            })?;
            Ok(p)
        });
        let player = match result {
            Ok(player) => player,
            Err(err) => return self.fail(ResolveError::Other(format!("{err:#}"))),
        };

        // Hide the status once frames arrive.
        player.paintable.connect_invalidate_contents(move |_| {
            let Some(inner) = weak.upgrade().filter(|i| i.generation.get() == generation) else {
                return;
            };
            if inner.status.is_visible() {
                inner.status.set_visible(false);
                if let Some(decoder) =
                    inner.player.try_borrow().ok().and_then(|p| p.as_ref().and_then(|p| p.decoder()))
                {
                    super::log_decoder(&inner.camera.borrow().tile_name(), &decoder);
                }
                inner.failures.set(0);
                let (id, lens) = {
                    let camera = inner.camera.borrow();
                    (camera.id.clone(), camera.lens)
                };
                (inner.on_problem)(&id, lens, None);
            }
        });
        self.picture.set_paintable(Some(&player.paintable));
        *self.player.borrow_mut() = Some(player);
    }

    fn fail(self: &Rc<Self>, err: ResolveError) {
        self.stop();
        let (id, lens, name) = {
            let camera = self.camera.borrow();
            (camera.id.clone(), camera.lens, camera.tile_name())
        };
        match &err {
            ResolveError::NotAuthorized => {
                eprintln!("lookout: {name}: the camera refused the user name or password");
                self.set_status(false, "Wrong user name or password");
                (self.on_problem)(&id, lens, Some("wrong user name or password"));
            }
            ResolveError::NoPassword => {
                eprintln!("lookout: {name}: no password in the keyring");
                self.set_status(false, "No saved password");
                (self.on_problem)(&id, lens, Some("no saved password"));
            }
            ResolveError::Other(message) => {
                let failures = self.failures.get() + 1;
                self.failures.set(failures);
                let delay = retry_delay(failures);
                eprintln!("lookout: {name}: {message}; retrying in {} s", delay.as_secs());
                self.set_status(false, &format!("{message}\nRetrying in {} s", delay.as_secs()));
                let weak = Rc::downgrade(self);
                let source = glib::timeout_add_local_once(delay, move || {
                    if let Some(inner) = weak.upgrade() {
                        // This source is finished: forget it before restarting.
                        inner.retry.borrow_mut().take();
                        Inner::start(&inner);
                    }
                });
                *self.retry.borrow_mut() = Some(source);
            }
        }
    }
}

/// 5 s, 10 s, 20 s, 40 s, then 60 s.
fn retry_delay(failures: u32) -> Duration {
    let factor = 2u32.saturating_pow(failures.saturating_sub(1));
    FIRST_RETRY.saturating_mul(factor).min(MAX_RETRY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_grows_and_caps() {
        let secs: Vec<u64> = (1..=7).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(secs, [5, 10, 20, 40, 60, 60, 60]);
        assert_eq!(retry_delay(100).as_secs(), 60);
    }
}
