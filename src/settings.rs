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
    // --- session state
    /// Main window size when it was last closed.
    pub window_width: i32,
    pub window_height: i32,
    pub window_maximized: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { theme: "system".into(), window_width: 1400, window_height: 820, window_maximized: false }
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
