//! Camera model shared by discovery, protocol and UI code.

use serde::{Deserialize, Serialize};

/// Which of a camera's encoded streams to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// Full resolution: used in single view.
    Main,
    /// Low resolution: used for grid tiles.
    Sub,
}

#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

/// A camera the user has added. Saved in the config file; its password is
/// kept in the system keyring under `id` (see `secrets`), never in the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedCamera {
    /// Stable id: the ONVIF endpoint (`urn:uuid:...`) for discovered
    /// cameras, so they are still recognized after an IP address change.
    pub id: String,
    pub name: String,
    /// IP address or host name.
    pub host: String,
    pub username: String,
    /// ONVIF device service URL, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_url: Option<String>,
    /// For cameras added by stream URL: play this instead of asking ONVIF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtsp_url: Option<String>,
    /// SHA-256 of the camera's HTTPS certificate, remembered on first use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    /// Watch the camera's events and notify about motion, people and rings.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alerts: bool,
    /// The name the camera last reported for itself (`odm:name`), to tell
    /// a name the camera gave from one the user chose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_name: Option<String>,
    /// Which lens the single view shows, from 0, on cameras with several (the
    /// OMVI 3i has a fixed panorama and a pan/tilt lens). Also the web API's
    /// channel. A grid tile's copy of the camera has the tile's lens here.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lens: usize,
    /// How many lenses the camera last reported: each gets a grid tile.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub lenses: usize,
}

fn one() -> usize {
    1
}

fn is_one(n: &usize) -> bool {
    *n == 1
}

/// A lens in a view's slot: the camera's id for the first one, "id#2" for
/// the second, and so on.
pub fn lens_ref(id: &str, lens: usize) -> String {
    match lens {
        0 => id.to_string(),
        n => format!("{id}#{}", n + 1),
    }
}

/// The camera id and lens (from 0) of a `lens_ref`.
pub fn split_lens_ref(text: &str) -> (&str, usize) {
    match text.rsplit_once('#').map(|(id, n)| (id, n.parse::<usize>())) {
        Some((id, Ok(n))) if n >= 1 => (id, n - 1),
        _ => (text, 0),
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl SavedCamera {
    /// Same camera, reached the same way: a running stream or event
    /// subscription for it is still valid (a new name does not matter).
    /// Which lens is not compared: events are the whole camera's.
    pub fn same_connection(&self, other: &SavedCamera) -> bool {
        (&self.id, &self.host, &self.username, &self.device_url, &self.rtsp_url)
            == (&other.id, &other.host, &other.username, &other.device_url, &other.rtsp_url)
    }

    /// The camera as each of its grid tiles shows it: one per lens.
    pub fn each_lens(&self) -> impl Iterator<Item = SavedCamera> + '_ {
        (0..self.lenses.max(1)).map(|lens| SavedCamera { lens, ..self.clone() })
    }

    /// The name on a grid tile: with the lens, if there are several.
    pub fn tile_name(&self) -> String {
        if self.lenses > 1 {
            format!("{} · lens {}", self.name, self.lens + 1)
        } else {
            self.name.clone()
        }
    }

    /// Take the name the camera reports for itself, unless the user named
    /// it in Lookout. A name counts as the user's unless it is a model name
    /// (`defaults`, e.g. "E1 Zoom", "E1Zoom") or the camera's own last name.
    /// Returns whether anything to save changed.
    pub fn adopt_name(&mut self, reported: &str, defaults: &[&str]) -> bool {
        let reported = reported.trim();
        if reported.is_empty() {
            return false;
        }
        let is_default = defaults.iter().any(|d| loosely_equal(d, &self.name))
            || self.camera_name.as_deref().is_some_and(|c| loosely_equal(c, &self.name));
        let mut changed = false;
        if is_default && self.name != reported {
            self.name = reported.to_string();
            changed = true;
        }
        if self.camera_name.as_deref() != Some(reported) {
            self.camera_name = Some(reported.to_string());
            changed = true;
        }
        changed
    }

    /// The ONVIF device service to ask, assuming Reolink's port 8000 when
    /// the camera was not discovered.
    pub fn onvif_url(&self) -> String {
        self.device_url.clone().unwrap_or_else(|| format!("http://{}:8000/onvif/device_service", self.host))
    }
}

/// Equal ignoring case, spaces and punctuation: "E1 Zoom" = "E1Zoom".
fn loosely_equal(a: &str, b: &str) -> bool {
    let simple =
        |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    simple(a) == simple(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(name: &str) -> SavedCamera {
        SavedCamera {
            id: "x".into(),
            name: name.into(),
            host: "192.0.2.1".into(),
            username: "admin".into(),
            device_url: None,
            rtsp_url: None,
            tls_fingerprint: None,
            alerts: false,
            camera_name: None,
            lens: 0,
            lenses: 1,
        }
    }

    #[test]
    fn model_names_give_way_to_the_cameras_name() {
        let mut c = camera("E1Zoom");
        assert!(c.adopt_name("Shed Camera", &["E1 Zoom", "E1Zoom"]));
        assert_eq!(c.name, "Shed Camera");
        // Renamed on the camera later: follow it.
        assert!(c.adopt_name("Workshop", &["E1 Zoom"]));
        assert_eq!(c.name, "Workshop");
        // Nothing new: nothing to save.
        assert!(!c.adopt_name("Workshop", &["E1 Zoom"]));
    }

    #[test]
    fn lenses_have_tiles_and_references() {
        let one = camera("Shed");
        assert_eq!(one.each_lens().map(|c| c.tile_name()).collect::<Vec<_>>(), ["Shed"]);
        let two = SavedCamera { lenses: 2, lens: 1, ..camera("Yard") };
        let tiles: Vec<_> = two.each_lens().map(|c| (c.lens, c.tile_name())).collect();
        assert_eq!(tiles, [(0, "Yard · lens 1".to_string()), (1, "Yard · lens 2".to_string())]);

        let id = "urn:uuid:0-1";
        assert_eq!((lens_ref(id, 0), lens_ref(id, 1)), (id.to_string(), format!("{id}#2")));
        assert_eq!(split_lens_ref(id), (id, 0));
        assert_eq!(split_lens_ref("urn:uuid:0-1#2"), (id, 1));
        assert_eq!(split_lens_ref("odd#name"), ("odd#name", 0));
    }

    #[test]
    fn the_users_names_stay() {
        let mut c = camera("Shop bench");
        assert!(c.adopt_name("Shed Camera", &["E1 Zoom", "E1Zoom"]));
        assert_eq!(c.name, "Shop bench", "the user's own name");
        assert_eq!(c.camera_name.as_deref(), Some("Shed Camera"));
        // Doorbell: "ReolinkVideoDoorbell" is its hardware name.
        let mut d = camera("ReolinkVideoDoorbell");
        d.adopt_name("Front door", &["Reolink Video Doorbell", "ReolinkVideoDoorbell"]);
        assert_eq!(d.name, "Front door");
    }
}
