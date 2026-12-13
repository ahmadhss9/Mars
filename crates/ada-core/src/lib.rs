//! Shared building blocks for Ada-style shells: Direct2D drawing (`gfx`),
//! springs (`anim`), HTTP (`http`), plain-text persistence (`store`), worker
//! threads (`worker`), colors (`theme`) and the pages/cards (`pages`).
//!
//! The window and shell (notch, taskbar, ...) live in the application.

pub mod anim;
pub mod clipboard;
pub mod gfx;
pub mod http;
pub mod pages;
pub mod store;
pub mod theme;
pub mod worker;
