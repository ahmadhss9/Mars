//! Pages shown in the expanded notch. The shell draws the header, arrows and
//! page dots; a page only draws inside the body rectangle it is given.
//!
//! Conventions for page modules:
//! - Constructor `pub fn new(waker: Waker) -> Self`.
//! - Slow work (network, file scans, WinRT) runs on a thread from
//!   `worker::spawn`; results go through the page's own mpsc channel, then
//!   `waker.wake()`. `poll` drains that channel on the UI thread.
//! - Persist with `crate::store` under a file name owned by the page.
//! - Use colors and sizes from `crate::theme`; draw only via `DrawCtx`.

mod calendar;
mod claude;
mod clipboard;
mod focus;
mod football;
mod games;
mod media;
mod notifications;
mod privacy;
mod reminders;
mod settings;
mod shelf;
mod system;
mod textfield;
mod todo;
mod weather;

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;

use crate::gfx::{Align, Color, DrawCtx, Point, Rect, TextStyle, Weight};
use crate::theme;
use crate::worker::Waker;

#[derive(Clone, Copy, Debug)]
pub enum Mouse {
    Move(Point),
    Down(Point),
    Up(Point),
    DoubleClick(Point),
    /// Wheel notches; positive means scrolled up / away from the user.
    Wheel(Point, f32),
    Leave,
}

/// Requests a page can make of the shell while handling input.
pub struct Host {
    pub hwnd: HWND,
    /// Set to take keyboard focus (e.g. a text field was clicked). The shell
    /// activates the window and routes `on_char`/`on_key` until `editing()`
    /// returns false or focus is lost.
    pub want_keyboard: bool,
}

pub trait Page {
    /// Shown at the top-left of the expanded notch.
    fn title(&self) -> String;

    fn settings_changed(&mut self) {}

    fn now_playing(&self) -> Option<String> { None }

    /// Suspend a page that can retain live state without a worker.
    fn suspend(&mut self) -> bool { false }

    /// Drains background results. Return true if a redraw is needed.
    fn poll(&mut self) -> bool {
        false
    }

    /// Called once per second. Return true if a redraw is needed.
    fn tick(&mut self) -> bool {
        false
    }

    /// Draws the page inside `area` (window DIPs).
    fn draw(&mut self, ctx: &mut DrawCtx, area: Rect);

    /// Mouse input inside `area`. Return true if a redraw is needed.
    fn on_mouse(&mut self, _ev: Mouse, _area: Rect, _host: &mut Host) -> bool {
        false
    }

    fn on_char(&mut self, _ch: char) -> bool {
        false
    }

    /// Virtual-key code of a key press while editing.
    fn on_key(&mut self, _vk: u16) -> bool {
        false
    }

    /// True while a text field is active; keeps the notch expanded.
    fn editing(&self) -> bool {
        false
    }

    /// True while something on this page should stay in view (e.g. a live
    /// match). The shell then switches to this page once and keeps the notch
    /// expanded until it returns false.
    fn keep_open(&self) -> bool {
        false
    }

    fn on_focus_lost(&mut self) -> bool {
        false
    }

    /// True if files dropped on the notch should go to this page.
    fn accepts_files(&self) -> bool {
        false
    }

    fn on_drop_files(&mut self, _paths: &[PathBuf]) -> bool {
        false
    }

    /// A "live activity" for the collapsed notch (e.g. music playing, a timer
    /// running). The highest-priority activity among all pages is shown.
    fn activity(&self) -> Option<Activity> {
        None
    }

    /// Background color the shell may use behind this page's live activity or
    /// summary (e.g. the cover art color). `None` = the shell's default.
    fn tint(&self) -> Option<Color> {
        None
    }

    /// Compact always-available view for a small pill when there is no live
    /// activity (e.g. weather icon + temperature). Draws inside `band`
    /// (~30 DIP tall, 72..230 DIP wide) and returns true; false = nothing to show.
    fn draw_summary(&mut self, _ctx: &mut DrawCtx, _band: Rect) -> bool {
        false
    }

    /// True while the summary animates (e.g. falling rain); the shell then
    /// redraws it about 20 times per second.
    fn summary_animating(&self) -> bool {
        false
    }

    /// Draws this page's live activity inside the collapsed notch `notch`
    /// (window DIPs; its width is at least `Activity::width`). The shell sets
    /// `ctx.opacity` for the cross-fade.
    fn draw_activity(&mut self, _ctx: &mut DrawCtx, _notch: Rect) {}

    /// True while the activity animates (e.g. audio bars); the shell then
    /// redraws every frame instead of once per tick.
    fn activity_animating(&self) -> bool {
        false
    }

    /// Accent color of this page's card on the Overview page; `None` = no card.
    /// The shell paints the card background (a gradient of this color) and
    /// border, then calls [`Page::draw_card`] for the content.
    fn card_accent(&self) -> Option<Color> {
        None
    }

    /// Draws the Overview card content inside `area` (window DIPs, already
    /// inset from the card edge; about 180..230 x 76 DIP). Keep it glanceable:
    /// one big value or line, one secondary line, at most a few controls.
    fn draw_card(&mut self, _ctx: &mut DrawCtx, _area: Rect) {}

    /// Mouse input inside the card `area` (same rect as `draw_card`).
    /// `Some(redraw)` = handled here (e.g. a play button); `None` = not
    /// handled, and on a click the shell opens this page instead.
    fn on_card_mouse(&mut self, _ev: Mouse, _area: Rect) -> Option<bool> {
        None
    }
}

/// See [`Page::activity`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Activity {
    /// Higher wins. Media 30, timers 20.
    pub priority: u8,
    /// Collapsed notch width needed, in DIPs (the default notch is 150).
    pub width: f32,
}

/// Stand-in until the real page module lands.
pub struct Placeholder {
    title: &'static str,
}

impl Placeholder {
    pub fn new(title: &'static str) -> Self {
        Self { title }
    }
}

impl Page for Placeholder {
    fn title(&self) -> String {
        self.title.to_string()
    }

    fn draw(&mut self, ctx: &mut DrawCtx, area: Rect) {
        ctx.stroke_rect(area, 12.0, theme::BORDER, 1.0, true);
        ctx.text("Coming soon", area, TextStyle::new(13.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center));
    }
}

/// One optional page an application can offer: the id stored in settings, the
/// label shown in the Settings page and the constructor.
#[derive(Clone, Copy)]
pub struct Feature {
    pub id: &'static str,
    pub label: &'static str,
    make: fn(Waker) -> Box<dyn Page>,
}

/// Every feature `ada-core` ships, in Ada's page order. Pass this (or a subset
/// from [`features`]) to [`build`]. The Settings page itself is always added
/// last and cannot be turned off.
pub const ALL_FEATURES: &[Feature] = &[
    Feature { id: "media", label: "Media & lyrics", make: |w| Box::new(media::MediaPage::new(w)) },
    Feature { id: "shelf", label: "File shelf", make: |w| Box::new(shelf::ShelfPage::new(w)) },
    Feature { id: "todo", label: "Todo", make: |w| Box::new(todo::TodoPage::new(w)) },
    Feature { id: "clipboard", label: "Clipboard history", make: |w| Box::new(clipboard::ClipboardPage::new(w)) },
    Feature { id: "calendar", label: "Calendar", make: |w| Box::new(calendar::CalendarPage::new(w)) },
    Feature { id: "focus", label: "Focus timer", make: |w| Box::new(focus::FocusPage::new(w)) },
    Feature { id: "reminders", label: "Reminders", make: |w| Box::new(reminders::RemindersPage::new(w)) },
    Feature { id: "weather", label: "Weather", make: |w| Box::new(weather::WeatherPage::new(w)) },
    Feature { id: "football", label: "Football", make: |w| Box::new(football::FootballPage::new(w)) },
    Feature { id: "system", label: "System monitor", make: |w| Box::new(system::SystemPage::new(w)) },
    Feature { id: "claude", label: "Claude usage", make: |w| Box::new(claude::ClaudePage::new(w)) },
    Feature { id: "notifications", label: "Notifications", make: |w| Box::new(notifications::NotificationsPage::new(w)) },
    Feature { id: "privacy", label: "Camera & mic", make: |w| Box::new(privacy::PrivacyPage::new(w)) },
    Feature { id: "games", label: "Game downloads", make: |w| Box::new(games::GamesPage::new(w)) },
];

/// Selects features from [`ALL_FEATURES`] by id, in the order given (unknown
/// ids are skipped).
pub fn features(ids: &[&str]) -> Vec<Feature> {
    ids.iter().filter_map(|id| ALL_FEATURES.iter().find(|f| f.id == *id).copied()).collect()
}

/// An application-specific on/off switch shown on the Settings page after the
/// features (e.g. Ada's "Mascot"). Stored as `key=1` / `key=0` in settings.txt;
/// the application reads the value itself.
#[derive(Clone, Copy)]
pub struct Flag {
    pub label: &'static str,
    pub key: &'static str,
    pub default_on: bool,
}

/// An application-specific setting with several options, shown on the Settings
/// page after the flags (e.g. "Background: Solid / Translucent / Glass").
/// Stored as `key=<value>`; clicking the row selects the next option.
#[derive(Clone, Copy)]
pub struct Choice {
    pub label: &'static str,
    pub key: &'static str,
    /// (stored value, label shown) pairs, in cycling order.
    pub options: &'static [(&'static str, &'static str)],
    /// Value used while the key is missing or unknown.
    pub default: &'static str,
}

/// Settings key holding the comma-separated ids of disabled features.
pub const DISABLED_KEY: &str = "disabled";

/// Builds the pages of every enabled feature in `features` (disabled ones are
/// never constructed, so their workers never start), with Settings last
/// (listing `features`, `flags` and `choices`).
/// Pages already in `existing` (keyed by feature id) are reused, so toggling
/// one feature does not reset the state of the others (e.g. a running timer).
pub fn build(
    waker: Waker,
    features: &[Feature],
    flags: &[Flag],
    choices: &[Choice],
    enabled: impl Fn(&str) -> bool,
    mut existing: Vec<(&'static str, Box<dyn Page>)>,
) -> Vec<(&'static str, Box<dyn Page>)> {
    let mut pages: Vec<(&'static str, Box<dyn Page>)> = Vec::new();
    let mut take = |id: &str| existing.iter().position(|(k, _)| *k == id).map(|i| existing.swap_remove(i).1);
    for feature in features {
        if !enabled(feature.id) {
            continue;
        }
        let page = take(feature.id).unwrap_or_else(|| (feature.make)(waker));
        pages.push((feature.id, page));
    }
    let settings = take(SETTINGS_ID)
        .unwrap_or_else(|| Box::new(settings::SettingsPage::new(waker, features, flags, choices)));
    pages.push((SETTINGS_ID, settings));
    pages
}

/// Id of the always-present Settings page.
pub const SETTINGS_ID: &str = "settings";
