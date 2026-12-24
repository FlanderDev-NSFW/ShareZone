//! The colors, in a light and a dark version. Elements get their colors while they are built, so
//! `Root::render` picks the version first ([`set_dark`]) and everything after it follows.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use gpui::{Rgba, WindowAppearance};
use sharezone_desktop::engine::Theme;

/// Light, dark.
#[derive(Clone, Copy)]
pub struct Color(u32, u32);

pub const BG: Color = Color(0xf4f5f7, 0x17191c);
pub const SIDEBAR: Color = Color(0xe9ecef, 0x1e2125);
pub const SIDEBAR_HOVER: Color = Color(0xdfe3e7, 0x2a2e33);
pub const CARD: Color = Color(0xffffff, 0x24282d);
/// A button or row under the mouse.
pub const HOVER: Color = Color(0xf0f2f4, 0x2f343a);
pub const BORDER: Color = Color(0xd6dae0, 0x3a4047);
pub const TEXT: Color = Color(0x1f2328, 0xe6e8eb);
pub const MUTED: Color = Color(0x5f6b7a, 0x9aa5b1);
/// Accent for text and thin lines.
pub const ACCENT: Color = Color(0x2e7d6b, 0x5fb8a3);
/// Accent as a background, under [`ON_ACCENT`] text.
pub const ACCENT_FILL: Color = Color(0x2e7d6b, 0x2e7d6b);
pub const ACCENT_FILL_HOVER: Color = Color(0x256a5a, 0x37937e);
pub const ON_ACCENT: Color = Color(0xffffff, 0xffffff);
pub const ACCENT_SOFT: Color = Color(0xdcefe9, 0x1f3a34);
pub const WARN: Color = Color(0xa15c00, 0xe0a34a);
pub const ERROR: Color = Color(0xb42318, 0xf0857b);
pub const ERROR_SOFT: Color = Color(0xfde8e7, 0x45211f);
pub const TOGGLE_OFF: Color = Color(0xb8bec7, 0x4a515a);
/// Behind a file without a picture.
pub const BLANK: Color = Color(0xe6e9ed, 0x2f343a);
pub const FIELD: Color = Color(0xffffff, 0x1b1e22);
pub const FIELD_BORDER: Color = Color(0xc9ced6, 0x4a515a);
pub const PLACEHOLDER: Color = Color(0x8b949e, 0x737d88);

static DARK: AtomicBool = AtomicBool::new(false);

pub fn rgb(c: Color) -> Rgba {
    gpui::rgb(if DARK.load(Relaxed) { c.1 } else { c.0 })
}

/// Returns what was set before.
pub fn set_dark(dark: bool) -> bool {
    DARK.swap(dark, Relaxed)
}

pub fn wants_dark(theme: Theme, system: WindowAppearance) -> bool {
    match theme {
        Theme::Light => false,
        Theme::Dark => true,
        Theme::System => matches!(system, WindowAppearance::Dark | WindowAppearance::VibrantDark),
    }
}
