//! The saved camera list and custom views: `~/.config/lookout/cameras.toml`.
//!
//! Holds no passwords: those are in the system keyring (see `secrets`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::camera::{lens_ref, split_lens_ref, SavedCamera};
use crate::discovery::DiscoveredDevice;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, rename = "camera")]
    pub cameras: Vec<SavedCamera>,
    #[serde(default, rename = "view")]
    pub views: Vec<View>,
}

/// A custom view: a fixed grid whose slots the user filled with cameras.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub id: String,
    pub name: String,
    /// "<rows>x<columns>", as the grid layouts.
    pub layout: String,
    /// A camera id (`camera::lens_ref`: "id#2" for its second lens) per
    /// slot, in reading order; "" is an empty slot. May be
    /// shorter than the layout (the rest is empty).
    #[serde(default)]
    pub slots: Vec<String>,
}

impl View {
    /// The camera (id and lens) in `slot`, if any.
    pub fn camera_at(&self, slot: usize) -> Option<(&str, usize)> {
        self.slots.get(slot).filter(|id| !id.is_empty()).map(|id| split_lens_ref(id))
    }

    /// How many different cameras it shows.
    pub fn cameras(&self) -> usize {
        let ids: std::collections::HashSet<&str> =
            self.slots.iter().filter(|s| !s.is_empty()).map(|s| split_lens_ref(s).0).collect();
        ids.len()
    }

    /// Put a camera with `lenses` lenses in `slot`: its first lens not yet
    /// in the view, so dropping it again adds the next one.
    pub fn place_camera(&mut self, slot: usize, id: &str, lenses: usize) {
        let lens = (0..lenses).find(|&lens| !self.slots.contains(&lens_ref(id, lens))).unwrap_or(0);
        self.place(slot, &lens_ref(id, lens));
    }

    /// Put `camera` (a lens reference) in `slot`. If the view already shows it elsewhere, the
    /// two slots swap, so a camera is never shown twice.
    fn place(&mut self, slot: usize, camera: &str) {
        let from = self.slots.iter().position(|id| id == camera);
        self.grow(slot + 1);
        match from {
            Some(from) => self.slots.swap(from, slot),
            None => self.slots[slot] = camera.to_string(),
        }
        self.trim();
    }

    /// Swap two slots' cameras (or a camera and an empty slot).
    pub fn swap(&mut self, a: usize, b: usize) {
        self.grow(a.max(b) + 1);
        self.slots.swap(a, b);
        self.trim();
    }

    pub fn clear(&mut self, slot: usize) {
        if let Some(id) = self.slots.get_mut(slot) {
            id.clear();
        }
        self.trim();
    }

    /// Change the grid. Slots past the new size are dropped.
    pub fn set_layout(&mut self, layout: &str, slots: usize) {
        self.layout = layout.to_string();
        self.slots.truncate(slots);
        self.trim();
    }

    fn grow(&mut self, len: usize) {
        if self.slots.len() < len {
            self.slots.resize(len, String::new());
        }
    }

    fn trim(&mut self) {
        while self.slots.last().is_some_and(String::is_empty) {
            self.slots.pop();
        }
    }
}

/// Lookout's config folder: `~/.config/lookout/`.
pub fn dir() -> PathBuf {
    gtk::glib::user_config_dir().join("lookout")
}

/// Write to a temporary file and rename it over the old one, so a crash
/// mid-write cannot leave a truncated file.
pub fn write_atomically(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().context("config path has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("could not write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("could not replace {}", path.display()))?;
    Ok(())
}

pub fn path() -> PathBuf {
    dir().join("cameras.toml")
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::load_from(&path())
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&path())
    }

    /// A missing file is an empty list. A file that cannot be read is an
    /// error, so the caller can keep it instead of overwriting it.
    fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("{} is not a valid camera list", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
        }
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        write_atomically(path, &toml::to_string_pretty(self)?)
    }

    pub fn get(&self, id: &str) -> Option<&SavedCamera> {
        self.cameras.iter().find(|c| c.id == id)
    }

    /// Add a camera, or replace the saved one with the same id.
    pub fn upsert(&mut self, camera: SavedCamera) {
        match self.cameras.iter_mut().find(|c| c.id == camera.id) {
            Some(existing) => *existing = camera,
            None => self.cameras.push(camera),
        }
    }

    /// Move camera `id` to just before camera `before`, or to the end when
    /// `before` is None. Returns whether the order changed.
    pub fn move_before(&mut self, id: &str, before: Option<&str>) -> bool {
        if before == Some(id) {
            return false;
        }
        let Some(from) = self.cameras.iter().position(|c| c.id == id) else { return false };
        let old: Vec<String> = self.cameras.iter().map(|c| c.id.clone()).collect();
        let camera = self.cameras.remove(from);
        let to = match before {
            Some(before) => match self.cameras.iter().position(|c| c.id == before) {
                Some(index) => index,
                None => {
                    self.cameras.insert(from, camera);
                    return false;
                }
            },
            None => self.cameras.len(),
        };
        self.cameras.insert(to, camera);
        self.cameras.iter().map(|c| c.id.as_str()).ne(old.iter().map(String::as_str))
    }

    /// Remove a camera, and take it out of every view.
    pub fn remove(&mut self, id: &str) -> Option<SavedCamera> {
        let index = self.cameras.iter().position(|c| c.id == id)?;
        for view in &mut self.views {
            while let Some(slot) = view.slots.iter().position(|s| split_lens_ref(s).0 == id) {
                view.clear(slot);
            }
        }
        Some(self.cameras.remove(index))
    }

    pub fn view(&self, id: &str) -> Option<&View> {
        self.views.iter().find(|v| v.id == id)
    }

    pub fn view_mut(&mut self, id: &str) -> Option<&mut View> {
        self.views.iter_mut().find(|v| v.id == id)
    }

    /// Add an empty view; returns its id.
    pub fn add_view(&mut self, name: &str, layout: &str) -> String {
        let id =
            (1..).map(|n| format!("view-{n}")).find(|id| self.view(id).is_none()).expect("an unused view id");
        self.views.push(View {
            id: id.clone(),
            name: name.to_string(),
            layout: layout.to_string(),
            slots: Vec::new(),
        });
        id
    }

    pub fn remove_view(&mut self, id: &str) -> bool {
        let before = self.views.len();
        self.views.retain(|v| v.id != id);
        self.views.len() != before
    }

    /// Follow saved cameras whose IP address changed (e.g. a new DHCP
    /// lease), matching them by ONVIF endpoint id. Returns whether anything
    /// changed.
    pub fn update_from_discovery(&mut self, devices: &[DiscoveredDevice]) -> bool {
        let mut changed = false;
        for camera in self.cameras.iter_mut().filter(|c| c.rtsp_url.is_none()) {
            let Some(device) = devices.iter().find(|d| d.endpoint == camera.id) else { continue };
            let host = device.host.to_string();
            let device_url = device.device_service_url().map(String::from);
            if camera.host != host || (device_url.is_some() && camera.device_url != device_url) {
                camera.host = host;
                camera.device_url = device_url.or(camera.device_url.take());
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(id: &str, host: &str) -> SavedCamera {
        SavedCamera {
            id: id.into(),
            name: "Front door".into(),
            host: host.into(),
            username: "admin".into(),
            device_url: Some(format!("http://{host}:8000/onvif/device_service")),
            rtsp_url: None,
            tls_fingerprint: None,
            alerts: false,
            camera_name: None,
            lens: 0,
            lenses: 1,
        }
    }

    fn device(endpoint: &str, host: &str) -> DiscoveredDevice {
        DiscoveredDevice {
            endpoint: endpoint.into(),
            host: host.parse().unwrap(),
            xaddrs: vec![format!("http://{host}:8000/onvif/device_service")],
            name: None,
            hardware: None,
        }
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lookout-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("cameras.toml")
    }

    #[test]
    fn round_trips_through_file() {
        let path = temp_path("round-trip");
        let mut config = Config::default();
        config.upsert(camera("urn:uuid:1", "192.0.2.37"));
        let mut manual = camera("manual-2", "cam.local");
        manual.device_url = None;
        manual.rtsp_url = Some("rtsp://cam.local/stream1".into());
        config.upsert(manual);
        config.save_to(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.to_lowercase().contains("password"), "no passwords in the file");
        let loaded = Config::load_from(&path).unwrap();
        assert_eq!(loaded.cameras, config.cameras);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_file_is_empty_and_bad_file_is_an_error() {
        let path = temp_path("missing");
        assert!(Config::load_from(&path).unwrap().cameras.is_empty());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "this is [not toml").unwrap();
        assert!(Config::load_from(&path).is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn dropping_a_camera_again_adds_its_next_lens() {
        let mut config = Config::default();
        config.upsert(camera("two", "192.0.2.1"));
        let id = config.add_view("Yard", "2x2");
        let view = config.view_mut(&id).unwrap();
        view.place_camera(0, "two", 2);
        view.place_camera(1, "two", 2);
        assert_eq!(view.slots, ["two", "two#2"]);
        assert_eq!((view.camera_at(1), view.cameras()), (Some(("two", 1)), 1));
        // Both are there: the first one moves.
        view.place_camera(2, "two", 2);
        assert_eq!(view.slots, ["", "two#2", "two"]);
        config.remove("two");
        assert!(config.view(&id).unwrap().slots.is_empty(), "every lens goes with the camera");
    }

    #[test]
    fn views_place_swap_and_shrink() {
        let mut config = Config::default();
        for id in ["a", "b", "c"] {
            config.upsert(camera(id, "192.0.2.1"));
        }
        let id = config.add_view("Front", "2x2");
        assert_eq!(id, "view-1");
        assert_eq!(config.add_view("Back", "1x2"), "view-2");
        let view = config.view_mut(&id).unwrap();
        view.place(3, "a");
        assert_eq!(view.slots, ["", "", "", "a"]);
        view.place(0, "b");
        // Already shown: it moves (swaps), never appears twice.
        view.place(1, "a");
        assert_eq!(view.slots, ["b", "a"]);
        view.place(1, "b");
        assert_eq!(view.slots, ["a", "b"]);
        view.swap(0, 2);
        assert_eq!(view.slots, ["", "b", "a"]);
        assert_eq!((view.camera_at(0), view.camera_at(1), view.camera_at(9)), (None, Some(("b", 0)), None));
        view.clear(2);
        assert_eq!(view.slots, ["", "b"]);
        view.place(3, "c");
        view.set_layout("1x2", 2);
        assert_eq!((view.layout.as_str(), view.slots.clone()), ("1x2", vec!["".to_string(), "b".into()]));
        // Removing a camera takes it out of the views.
        config.remove("b");
        assert!(config.view(&id).unwrap().slots.is_empty());
        assert!(config.remove_view("view-2"));
        assert!(!config.remove_view("view-2"));
        // A freed id is used again.
        assert_eq!(config.add_view("Again", "3x3"), "view-2");
    }

    #[test]
    fn views_round_trip_through_file() {
        let path = temp_path("views");
        let mut config = Config::default();
        config.upsert(camera("a", "192.0.2.1"));
        let id = config.add_view("Front", "1x3");
        config.view_mut(&id).unwrap().place(2, "a");
        config.save_to(&path).unwrap();
        let loaded = Config::load_from(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(loaded.views, config.views);
        assert_eq!(loaded.views[0].camera_at(2), Some(("a", 0)));
    }

    #[test]
    fn moves_cameras() {
        let mut config = Config::default();
        for id in ["a", "b", "c", "d"] {
            config.upsert(camera(id, "192.0.2.1"));
        }
        let order = |c: &Config| c.cameras.iter().map(|c| c.id.as_str()).collect::<String>();
        assert!(config.move_before("d", Some("a")));
        assert_eq!(order(&config), "dabc");
        assert!(config.move_before("d", Some("c"))); // Down the list.
        assert_eq!(order(&config), "abdc");
        assert!(config.move_before("a", None));
        assert_eq!(order(&config), "bdca");
        // Dropped where it already is, on itself, or with unknown ids.
        assert!(!config.move_before("d", Some("c")));
        assert!(!config.move_before("a", None));
        assert!(!config.move_before("b", Some("b")));
        assert!(!config.move_before("x", None));
        assert!(!config.move_before("b", Some("x")));
        assert_eq!(order(&config), "bdca");
    }

    #[test]
    fn upsert_replaces_and_remove_removes() {
        let mut config = Config::default();
        config.upsert(camera("a", "192.0.2.37"));
        let mut renamed = camera("a", "192.0.2.37");
        renamed.name = "Garage".into();
        config.upsert(renamed);
        assert_eq!(config.cameras.len(), 1);
        assert_eq!(config.get("a").unwrap().name, "Garage");
        assert!(config.remove("a").is_some());
        assert!(config.remove("a").is_none());
    }

    #[test]
    fn follows_ip_address_changes() {
        let mut config = Config::default();
        config.upsert(camera("urn:uuid:1", "192.0.2.37"));
        assert!(!config.update_from_discovery(&[device("urn:uuid:1", "192.0.2.37")]));
        assert!(config.update_from_discovery(&[device("urn:uuid:1", "192.0.2.50")]));
        let c = config.get("urn:uuid:1").unwrap();
        assert_eq!(c.host, "192.0.2.50");
        assert_eq!(c.device_url.as_deref(), Some("http://192.0.2.50:8000/onvif/device_service"));
    }
}
