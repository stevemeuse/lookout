//! Lookout's look: an always-dark canvas, translucent rounded panels, small
//! grey upper-case labels, pill buttons with a cyan border when active.
//!
//! Colours are named by meaning and only written here: other code uses
//! the CSS classes below, never a colour value. The light/dark theme
//! (`theme.rs`) only changes the chrome: menus, dialogs, the title bar.

use std::fmt;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Color {
    r: u8,
    g: u8,
    b: u8,
    /// 0–255, like QColor's alpha.
    a: u8,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color { r, g, b, a: 255 }
}

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color { r, g, b, a }
}

impl Color {
    pub const fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }

    /// Like QColor::lighter(percent), roughly: each channel scaled up.
    pub fn lighter(self, percent: u16) -> Color {
        let scale = |c: u8| (u16::from(c) * percent / 100).min(255) as u8;
        Color { r: scale(self.r), g: scale(self.g), b: scale(self.b), a: self.a }
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.a == 255 {
            write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            write!(f, "rgba({}, {}, {}, {:.3})", self.r, self.g, self.b, f64::from(self.a) / 255.0)
        }
    }
}

// The palette.
/// Canvas and status bar.
pub const BG_COLOR: Color = rgb(0x10, 0x16, 0x1c);
/// Window background around the canvas: the gaps between tiles, the sidebar.
pub const SPACE_COLOR: Color = rgb(0x1a, 0x23, 0x2c);
/// Normal text.
pub const TEXT_COLOR: Color = rgb(0xe8, 0xee, 0xf2);
/// Labels, status-bar text.
pub const DIM_TEXT: Color = rgb(200, 210, 220);
/// Disabled controls.
pub const OFFLINE: Color = rgb(150, 150, 150);
/// The main reading. Unused so far; kept so the palette stays complete.
#[allow(dead_code)]
pub const FORWARD_COLOR: Color = rgb(0xff, 0x9f, 0x1c);
/// The second reading, the target, the active border.
pub const REFLECTED_COLOR: Color = rgb(0x3a, 0xd6, 0xff);
/// Connected, OK.
pub const GOOD_COLOR: Color = rgb(0x3d, 0xdc, 0x84);
/// Caution.
pub const WARN_COLOR: Color = rgb(0xff, 0xd6, 0x0a);
/// Error, disconnected.
pub const BAD_COLOR: Color = rgb(0xff, 0x5d, 0x5d);
/// Recording, and here: something detected (motion, a person, a ring).
pub const REC_COLOR: Color = rgb(0xe6, 0x39, 0x46);
pub const PANEL_BG: Color = rgba(16, 22, 28, 200);
pub const PANEL_HOVER: Color = rgba(48, 62, 76, 230);
pub const PANEL_DOWN: Color = rgba(255, 159, 28, 150);
pub const PANEL_BORDER: Color = rgba(255, 255, 255, 60);

/// The application stylesheet.
pub fn css() -> String {
    // A state tint like PillButton.set_highlight: faint fill, stronger
    // border, lighter text, all in the state's colour.
    let detected_bg = REC_COLOR.with_alpha(60);
    let detected_border = REC_COLOR.with_alpha(170);
    let detected_text = REC_COLOR.lighter(120);
    format!(
        "
/* ---- The canvas: everything in the main window but the menu bar ---- */
.lookout-canvas {{ background-color: {SPACE_COLOR}; color: {TEXT_COLOR}; }}
/* Menus opened from the canvas (a camera's ⋯ menu) are dark panels in
   every theme; the menu bar's menus follow the theme. */
.lookout-canvas popover > contents {{
    background-color: {SPACE_COLOR};
    color: {TEXT_COLOR};
    border: 1px solid {PANEL_BORDER};
}}
.lookout-canvas popover > arrow {{ background-color: {SPACE_COLOR}; border-color: {PANEL_BORDER}; }}
.lookout-canvas popover button {{ color: {TEXT_COLOR}; }}
.lookout-canvas popover button:hover {{ background-color: {PANEL_HOVER}; }}
/* A menu's hidden scrollbar still sets its minimum height: with themes whose
   slider is at least 40px tall (Mint-Y), a one-item menu (Help) gets an empty
   gap below the item. Menus here never scroll. */
popover.menu scrollbar slider {{ min-height: 0; min-width: 0; }}
.lookout-view {{ background-color: {BG_COLOR}; }}
.lookout-grid {{ background-color: {SPACE_COLOR}; }}
.lookout-tile {{ background-color: {BG_COLOR}; }}

/* Small grey upper-case labels (ReadoutBox's label). */
.lookout-label {{ color: {DIM_TEXT}; font-size: smaller; font-weight: bold; }}
.lookout-dim {{ color: {DIM_TEXT}; }}
.lookout-bad {{ color: {BAD_COLOR}; }}
.lookout-warn {{ color: {WARN_COLOR}; }}
.lookout-big {{ font-size: 145%; font-weight: bold; }}

/* Translucent rounded panels (paint_panel). */
.lookout-panel {{
    background-color: {PANEL_BG};
    border: 1px solid {PANEL_BORDER};
    border-radius: 6px;
}}
.lookout-tile-name {{ margin: 6px; padding: 2px 8px; }}
.lookout-ptz {{ padding: 10px 12px; }}
.lookout-tile-status {{ padding: 10px 14px; color: {TEXT_COLOR}; }}

/* Something detected: a tinted pill and a frame around the tile. */
.lookout-tile-activity {{
    margin: 6px;
    padding: 2px 10px;
    background-color: {detected_bg};
    border: 1.5px solid {detected_border};
    border-radius: 6px;
    color: {detected_text};
    font-weight: bold;
}}
.lookout-tile-alert {{ outline: 2px solid {REC_COLOR}; outline-offset: -2px; }}

/* Pill buttons (PillButton): bold, translucent; cyan border when active. */
button.lookout-pill, menubutton.lookout-pill > button {{
    background-image: none;
    background-color: {PANEL_BG};
    border: 1px solid {PANEL_BORDER};
    border-radius: 6px;
    box-shadow: none;
    color: {TEXT_COLOR};
    font-weight: bold;
    padding: 2px 12px;
    min-height: 24px;
}}
menubutton.lookout-pill > button {{ padding: 2px 6px; }}
button.lookout-pill:hover, menubutton.lookout-pill > button:hover {{ background-color: {PANEL_HOVER}; }}
button.lookout-pill:active, menubutton.lookout-pill > button:active {{ background-color: {PANEL_DOWN}; }}
button.lookout-pill:checked, menubutton.lookout-pill > button:checked {{
    border: 2px solid {REFLECTED_COLOR};
    color: {REFLECTED_COLOR};
    background-color: {PANEL_BG};
}}
/* Talk, while held: the microphone is live. */
button.lookout-pill.lookout-talking {{
    border: 2px solid {REC_COLOR};
    color: {TEXT_COLOR};
    background-color: {REC_COLOR};
}}
button.lookout-pill:disabled, button.lookout-pill:checked:disabled {{
    color: {OFFLINE};
    border: 1px solid {PANEL_BORDER};
}}

/* ---- Sidebar ---- */
/* Reordering: the row being dragged fades; a line shows where it will go. */
.lookout-sidebar row.lookout-dragging {{ opacity: 0.4; }}
.lookout-sidebar row.lookout-drop-above {{ box-shadow: inset 0 2px {REFLECTED_COLOR}; }}
.lookout-sidebar row.lookout-drop-below {{ box-shadow: inset 0 -2px {REFLECTED_COLOR}; }}
/* Custom views: the slot a camera would be dropped in, and the tile being dragged. */
.lookout-drop-slot {{ box-shadow: inset 0 0 0 3px {REFLECTED_COLOR}; }}
.lookout-tile.lookout-dragging, overlay.lookout-dragging {{ opacity: 0.4; }}
.lookout-sidebar list {{ background-color: transparent; color: {TEXT_COLOR}; }}
.lookout-sidebar row {{
    border-radius: 6px;
    border: 1px solid transparent;
    margin: 1px 0;
}}
.lookout-sidebar row:hover {{ background-color: {PANEL_HOVER}; }}
.lookout-sidebar row:selected {{
    background-color: {PANEL_BG};
    border: 2px solid {REFLECTED_COLOR};
    color: {TEXT_COLOR};
}}
.lookout-sidebar row:selected .lookout-name {{ color: {REFLECTED_COLOR}; }}
.lookout-name {{ font-weight: bold; }}

/* ---- Status bar ---- */
.lookout-statusbar {{ background-color: {BG_COLOR}; color: {DIM_TEXT}; padding: 3px 8px; }}
.lookout-good {{ color: {GOOD_COLOR}; }}

/* ---- Messages in the video area ---- */
.lookout-message-title {{ font-size: 145%; font-weight: bold; color: {TEXT_COLOR}; }}
.lookout-message-icon {{ color: {BAD_COLOR}; }}
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_print_as_css() {
        assert_eq!(BG_COLOR.to_string(), "#10161c");
        assert_eq!(DIM_TEXT.to_string(), "#c8d2dc");
        assert_eq!(PANEL_BORDER.to_string(), "rgba(255, 255, 255, 0.235)");
        assert_eq!(rgb(100, 200, 250).lighter(120).to_string(), "#78f0ff");
    }

    #[test]
    fn stylesheet_parses() {
        gtk::init().expect("GTK needs a display (in CI: xvfb-run)");
        let provider = gtk::CssProvider::new();
        let errors = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = errors.clone();
        provider.connect_parsing_error(move |_, section, error| {
            sink.borrow_mut().push(format!("{}: {error}", section.to_str()));
        });
        provider.load_from_string(&css());
        assert!(errors.borrow().is_empty(), "{:?}", errors.borrow());
    }
}
