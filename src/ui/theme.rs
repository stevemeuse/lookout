//! System / Light / Dark for the chrome: menus, dialogs and the title bar
//! (GTK marks the X11 window as dark, and the window manager follows). The
//! camera views are always dark (`style.rs`).
//!
//! "System" follows the desktop's preference from the settings portal
//! (`org.freedesktop.appearance color-scheme`), as it changes. When the
//! desktop has no preference, the GTK theme is used as it is.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

/// (setting value, menu label), in menu order.
pub const THEMES: [(&str, &str); 3] = [("system", "System"), ("light", "Light"), ("dark", "Dark")];

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SETTINGS: &str = "org.freedesktop.portal.Settings";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Preference {
    None,
    Dark,
    Light,
}

pub struct ThemeManager {
    settings: gtk::Settings,
    /// The GTK theme the app started with.
    original_theme: Option<String>,
    mode: RefCell<String>,
    desktop: RefCell<Preference>,
    portal: Option<gio::DBusProxy>,
}

impl ThemeManager {
    pub fn new() -> Rc<Self> {
        let settings = gtk::Settings::default().expect("GTK is initialized");
        let original_theme = settings.gtk_theme_name().map(|t| t.to_string());
        let portal = gio::DBusProxy::for_bus_sync(
            gio::BusType::Session,
            gio::DBusProxyFlags::DO_NOT_AUTO_START,
            None,
            PORTAL_NAME,
            PORTAL_PATH,
            PORTAL_SETTINGS,
            None::<&gio::Cancellable>,
        )
        .ok();
        let manager = Rc::new(Self {
            settings,
            original_theme,
            mode: RefCell::new("system".into()),
            desktop: RefCell::new(Preference::None),
            portal,
        });
        *manager.desktop.borrow_mut() = manager.read_preference();
        if let Some(portal) = &manager.portal {
            let weak = Rc::downgrade(&manager);
            portal.connect_local("g-signal", false, move |args| {
                let signal: String = args[2].get().unwrap_or_default();
                let params: Option<glib::Variant> = args[3].get().ok();
                if let (Some(manager), "SettingChanged", Some(params)) =
                    (weak.upgrade(), signal.as_str(), params)
                {
                    let namespace = params.child_value(0).str().map(String::from);
                    let key = params.child_value(1).str().map(String::from);
                    if namespace.as_deref() == Some("org.freedesktop.appearance")
                        && key.as_deref() == Some("color-scheme")
                    {
                        *manager.desktop.borrow_mut() = preference_from(&params.child_value(2));
                        manager.apply();
                    }
                }
                None
            });
        }
        manager
    }

    /// "system", "light" or "dark"; anything else counts as "system".
    pub fn set_mode(&self, mode: &str) {
        let mode = if THEMES.iter().any(|(m, _)| *m == mode) { mode } else { "system" };
        *self.mode.borrow_mut() = mode.to_string();
        self.apply();
    }

    fn apply(&self) {
        let dark = match (self.mode.borrow().as_str(), *self.desktop.borrow()) {
            ("dark", _) | ("system", Preference::Dark) => Some(true),
            ("light", _) | ("system", Preference::Light) => Some(false),
            _ => None, // System, no preference: the theme as it is.
        };
        let theme = match dark {
            // A dark theme (e.g. Mint-Y-Dark-Aqua) has no light variant:
            // switch to its light sibling when there is one.
            Some(false) => self.original_theme.as_deref().map(light_sibling),
            _ => self.original_theme.clone(),
        };
        if let Some(theme) = theme {
            if self.settings.gtk_theme_name().as_deref() != Some(theme.as_str()) {
                self.settings.set_gtk_theme_name(Some(&theme));
            }
        }
        self.settings.set_gtk_application_prefer_dark_theme(dark == Some(true));
    }

    fn read_preference(&self) -> Preference {
        let Some(portal) = &self.portal else { return Preference::None };
        portal
            .call_sync(
                "Read",
                Some(&("org.freedesktop.appearance", "color-scheme").to_variant()),
                gio::DBusCallFlags::NONE,
                1000,
                None::<&gio::Cancellable>,
            )
            .map(|reply| preference_from(&reply.child_value(0)))
            .unwrap_or(Preference::None)
    }
}

/// The portal's color-scheme: 0 no preference, 1 dark, 2 light, wrapped
/// in one or more variants.
fn preference_from(value: &glib::Variant) -> Preference {
    let mut value = value.clone();
    while value.type_() == glib::VariantTy::VARIANT {
        match value.as_variant() {
            Some(inner) => value = inner,
            None => break,
        }
    }
    match value.get::<u32>() {
        Some(1) => Preference::Dark,
        Some(2) => Preference::Light,
        _ => Preference::None,
    }
}

/// "Mint-Y-Dark-Aqua" → "Mint-Y-Aqua", "Adwaita-dark" → "Adwaita", when
/// that theme is installed; otherwise the theme unchanged.
fn light_sibling(theme: &str) -> String {
    let candidate = theme.replace("-Dark-", "-").replace("-Dark", "").replace("-dark", "");
    if candidate != theme && theme_installed(&candidate) {
        candidate
    } else {
        theme.to_string()
    }
}

fn theme_installed(name: &str) -> bool {
    let mut dirs = vec![glib::home_dir().join(".themes"), glib::user_data_dir().join("themes")];
    dirs.extend(glib::system_data_dirs().into_iter().map(|d| d.join("themes")));
    name == "Adwaita" || dirs.iter().any(|d| d.join(name).join("gtk-4.0").is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_portal_values() {
        let dark = 1u32.to_variant().to_variant().to_variant();
        assert_eq!(preference_from(&dark), Preference::Dark);
        assert_eq!(preference_from(&2u32.to_variant()), Preference::Light);
        assert_eq!(preference_from(&0u32.to_variant().to_variant()), Preference::None);
    }
}
