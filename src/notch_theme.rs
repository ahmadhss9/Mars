//! Ada's notch geometry, springs and chrome sizes, on top of the shared colors
//! from `ada_core::theme` (re-exported so `theme::TEXT` etc. keep working).

use ada_core::gfx::Rect;

pub use ada_core::theme::notch::COLLAPSED_H;
pub use ada_core::theme::*;

pub const COLLAPSED_W: f32 = 150.0;
pub const EXPANDED_W: f32 = 420.0;
pub const EXPANDED_H: f32 = 140.0;
/// Width of the expanded panel while the Overview page (cards) is shown.
pub const OVERVIEW_W: f32 = 680.0;
/// Overview layout: side inset of the card row, gap between cards, corner radius.
pub const CARD_INSET: f32 = 14.0;
pub const CARD_GAP: f32 = 8.0;
pub const CARD_RADIUS: f32 = 14.0;
/// "Minimal notch" setting: a small, empty pill.
pub const MINIMAL_W: f32 = 104.0;
pub const MINIMAL_H: f32 = 24.0;
/// Size while showing a peek (notification, timer finished, ...).
pub const PEEK_W: f32 = 360.0;
pub const PEEK_H: f32 = 64.0;
/// Bottom corner radius = BASE + GROWTH * expansion (clamped to half the size).
pub const BOTTOM_RADIUS_BASE: f32 = 14.0;
pub const BOTTOM_RADIUS_GROWTH: f32 = 18.0;
/// Concave top "ear" radius = BASE + GROWTH * expansion.
pub const EAR_RADIUS_BASE: f32 = 10.0;
pub const EAR_RADIUS_GROWTH: f32 = 12.0;
/// Size springs (stiffness 230, damping 19 - a visible bounce).
pub const SIZE_STIFFNESS: f32 = 230.0;
pub const SIZE_DAMPING: f32 = 19.0;
/// Horizontal slide distance when switching pages.
pub const PAGE_SLIDE: f32 = 90.0;

/// Window size: room for the ears and spring overshoot.
pub const WINDOW_W: f32 = 780.0;
pub const WINDOW_H: f32 = 190.0;

pub const HEADER_H: f32 = 30.0;
/// Page content area, relative to the expanded panel's top-left corner.
pub const BODY: Rect = Rect { x: 38.0, y: 32.0, w: EXPANDED_W - 76.0, h: BODY_H };
pub const ARROW_RADIUS: f32 = 9.0;
pub const ARROW_INSET: f32 = 18.0;
pub const DOTS_Y: f32 = 130.0;
pub const DOT_SIZE: f32 = 5.0;
pub const DOT_ACTIVE_W: f32 = 14.0;
pub const DOT_GAP: f32 = 5.0;
