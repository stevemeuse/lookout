//! The saved camera list: `~/.config/lookout/cameras.toml`.
//!
//! Holds no passwords: those are in the system keyring (see `secrets`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::camera::SavedCamera;
use crate::discovery::DiscoveredDevice;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, rename = "camera")]
    pub cameras: Vec<SavedCamera>,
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

    pub fn remove(&mut self, id: &str) -> Option<SavedCamera> {
        let index = self.cameras.iter().position(|c| c.id == id)?;
        Some(self.cameras.remove(index))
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
