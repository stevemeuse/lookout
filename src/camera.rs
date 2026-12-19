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
}

impl SavedCamera {
    /// Same camera, reached the same way and shown under the same name:
    /// a running stream or event subscription for it is still valid.
    pub fn same_connection(&self, other: &SavedCamera) -> bool {
        (&self.id, &self.name, &self.host, &self.username, &self.device_url, &self.rtsp_url)
            == (&other.id, &other.name, &other.host, &other.username, &other.device_url, &other.rtsp_url)
    }

    /// The ONVIF device service to ask, assuming Reolink's port 8000 when
    /// the camera was not discovered.
    pub fn onvif_url(&self) -> String {
        self.device_url
            .clone()
            .unwrap_or_else(|| format!("http://{}:8000/onvif/device_service", self.host))
    }
}
