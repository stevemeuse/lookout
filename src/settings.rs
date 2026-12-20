//! App settings (not cameras): `~/.config/lookout/settings.toml`.

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Menus, dialogs and title bar: "system" | "light" | "dark". The
    /// camera views are always dark.
    pub theme: String,
    // --- session state: how the window was left, restored at start-up
    /// Main window size when it was last closed.
    pub window_width: i32,
    pub window_height: i32,
    pub window_maximized: bool,
    /// Sidebar width in pixels.
    pub sidebar_width: i32,
    /// The camera list (sidebar) is shown.
    pub show_sidebar: bool,
    /// "grid" | "single"
    pub view: String,
    /// The camera last shown in single view (its id).
    pub camera: Option<String>,
    /// Single view plays the main stream (else the substream).
    pub main_stream: bool,
    /// The pan/tilt/zoom/focus panel is shown.
    pub show_controls: bool,
    /// Grid layout: "auto" (all cameras) or "<rows>x<columns>", e.g. "2x2".
    pub grid_layout: String,
    /// The grid page shown, from 0 (fixed layouts with more cameras than slots).
    pub grid_page: usize,
    /// The custom view shown in the grid (its id), or None for all cameras.
    pub grid_view: Option<String>,
    /// Volume of a camera's microphone when listening (1.0 = as sent).
    pub listen_volume: f64,
    /// Volume of the computer's microphone when talking (1.0 = as recorded).
    pub talk_volume: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            window_width: 1400,
            window_height: 820,
            window_maximized: false,
            sidebar_width: 272,
            show_sidebar: true,
            view: "grid".into(),
            camera: None,
            main_stream: true,
            show_controls: true,
            grid_layout: "auto".into(),
            grid_page: 0,
            grid_view: None,
            listen_volume: 1.0,
            talk_volume: 1.0,
        }
    }
}

pub fn path() -> PathBuf {
    config::dir().join("settings.toml")
}

impl Settings {
    /// Missing or unreadable settings fall back to the defaults: unlike the
    /// camera list, nothing here is worth stopping for.
    pub fn load() -> Self {
        match std::fs::read_to_string(path()) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                eprintln!("lookout: {} is not valid, using defaults: {err}", path().display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        config::write_atomically(&path(), &toml::to_string_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_missing_fields_keep_defaults() {
        let settings: Settings = toml::from_str("theme = \"dark\"\nsomething_old = 1\n").unwrap();
        assert_eq!(settings.theme, "dark");
        assert_eq!(settings.window_width, Settings::default().window_width);
    }
}
