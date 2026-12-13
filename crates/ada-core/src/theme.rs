//! Visual constants shared by every shell: colors and the page body height.
//! Window/notch geometry belongs to the application (see [`notch`] for the
//! one value pages need when drawing a live activity).

use crate::gfx::Color;

/// Height of the page body area every page is designed for (DIPs).
pub const BODY_H: f32 = 88.0;

/// Collapsed-notch metrics that page code (`Page::draw_activity`) relies on.
pub mod notch {
    /// Height of the collapsed notch; a live activity is centered in it.
    pub const COLLAPSED_H: f32 = 30.0;
}

pub const BG: Color = Color::rgba(0.0, 0.0, 0.0, 1.0);
pub const TEXT: Color = Color::rgba(1.0, 1.0, 1.0, 1.0);
pub const TEXT_DIM: Color = Color::rgba(1.0, 1.0, 1.0, 0.62);
pub const TEXT_FAINT: Color = Color::rgba(1.0, 1.0, 1.0, 0.38);
pub const CARD: Color = Color::rgba(1.0, 1.0, 1.0, 0.08);
pub const CARD_HOVER: Color = Color::rgba(1.0, 1.0, 1.0, 0.14);
pub const BORDER: Color = Color::rgba(1.0, 1.0, 1.0, 0.32);
pub const ACCENT: Color = Color::rgba(0.20, 0.86, 0.36, 1.0);
pub const WARN: Color = Color::rgba(1.0, 0.72, 0.16, 1.0);
pub const DANGER: Color = Color::rgba(1.0, 0.30, 0.28, 1.0);
pub const BLUE: Color = Color::rgba(0.30, 0.62, 1.0, 1.0);
