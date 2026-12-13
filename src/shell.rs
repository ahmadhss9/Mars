//! The notch window: geometry and animation, header, page navigation, input
//! routing, file drops and the tray icon.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{RegisterDragDrop, RevokeDragDrop};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::dashboard::{self, Panel};
use crate::desktop_clock::DesktopClock;
use crate::droptarget::{self, DropData, DropHandler};
use crate::identity;
use crate::island_input::{self, WM_ISLAND_DISMISS};
use crate::mascot::Mascot;
use crate::notch_theme as theme;
use crate::settings::{self, Accent, Appearance, Background, IslandGeometry, Position, Runtime, Settings};
use crate::update;
use ada_core::anim::Spring;
use ada_core::gfx::{Align, Color, DrawCtx, Gfx, Point, Rect, TextStyle, Weight};
use ada_core::pages::{self, Host, Mouse, Page};
use ada_core::store;
use ada_core::worker::{self, Peek, ShellCmd, Waker, WM_APP_CMD, WM_APP_WAKE};

const WM_APP_TRAY: u32 = WM_APP + 2;
pub const WM_OPEN_DASHBOARD: u32 = WM_APP + 5;
pub const WM_SET_STARTUP: u32 = WM_APP + 6;
pub const WM_TOGGLE_ISLAND: u32 = WM_APP + 7;
pub const WM_RESET_ISLAND_POSITION: u32 = WM_APP + 8;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_ANIM: usize = 1;
const TIMER_TICK: usize = 2;
const TIMER_COLLAPSE: usize = 3;
const TIMER_MASCOT: usize = 4;
const TIMER_PEEK: usize = 5;
const TIMER_ISLAND_PRESS: usize = 6;
const MENU_STARTUP: usize = 1;
const MENU_EXIT: usize = 2;
const MENU_MASCOT: usize = 3;
const MENU_MINIMAL: usize = 4;
const MENU_MONITOR_FIRST: usize = 5;
/// Tray "Background" submenu ids: MENU_BG_FIRST + index into `Background::ALL`.
const MENU_BG_FIRST: usize = 40;
const MENU_UPDATE: usize = 4_000;
const MENU_OPEN: usize = 4_001;
const MENU_SETTINGS: usize = 4_002;
const MENU_VISIBILITY: usize = 4_003;
const MENU_ISLAND_ENABLED: usize = 4_004;
const MENU_WIDGETS: usize = 4_005;
/// Ctrl+Tab / Ctrl+Shift+Tab page switching, registered only while the cursor is on the notch.
const HOTKEY_NEXT: i32 = 1;
const HOTKEY_PREV: i32 = 2;
/// Id of the Overview page (cards of other pages), always first when shown.
const OVERVIEW_ID: &str = "overview";
/// Overview cards in display order with their preferred widths (DIPs); pages
/// Preferred Overview card widths (DIPs) by page id; cards are scaled to fit.
const CARD_WIDTHS: &[(&str, f32)] = &[
    ("media", 220.0),
    ("system", 150.0),
    ("calendar", 206.0),
    ("claude", 156.0),
    ("football", 196.0),
    ("weather", 160.0),
    ("focus", 170.0),
    ("todo", 186.0),
    ("reminders", 186.0),
];
const OTHER_CARD_W: f32 = 180.0;
/// Cards shown until the user picks their own (setting `overview_cards`).
const DEFAULT_CARDS: &[&str] = &["media", "system", "calendar", "claude"];
/// More than this would make the cards too narrow to read.
const MAX_CARDS: usize = 4;
/// Card editor chips.
const CHIP_W: f32 = 102.0;
const CHIP_H: f32 = 26.0;
const CHIP_GAP: f32 = 6.0;
/// Width of the "move left" zone at a selected chip's right end.
const CHIP_MOVE_W: f32 = 22.0;
/// Card content inset from the card edge.
const CARD_PAD_X: f32 = 10.0;
const CARD_PAD_Y: f32 = 6.0;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = identity::NAME_WIDE;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

#[derive(Default)]
struct Battery {
    percent: Option<u8>,
    plugged: bool,
}

fn read_battery() -> Battery {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe {
        let _ = GetSystemPowerStatus(&mut s);
    }
    let has_battery = s.BatteryFlag != 128 && s.BatteryFlag != 255;
    Battery {
        percent: (has_battery && s.BatteryLifePercent <= 100).then_some(s.BatteryLifePercent),
        plugged: s.ACLineStatus == 1,
    }
}

struct Monitor {
    handle: HMONITOR,
    rect: RECT,
    work: RECT,
    device: String,
    primary: bool,
}

struct FloatingIsland {
    monitor: HMONITOR,
    work: RECT,
    origin: POINT,
}

#[derive(Clone, Copy)]
struct IslandPress {
    start: POINT,
    grab: Point,
    moving: bool,
    opens_on_click: bool,
}

impl IslandPress {
    fn origin_at(self, cursor: POINT, scale: f32) -> POINT {
        POINT {
            x: cursor.x - (self.grab.x * scale).round() as i32,
            y: cursor.y - (self.grab.y * scale).round() as i32,
        }
    }
}

fn floating_origin(origin: POINT, work: RECT, panel: Rect, scale: f32) -> POINT {
    let left = (panel.x * scale).floor() as i32;
    let right = (panel.right() * scale).ceil() as i32;
    let bottom = (panel.bottom() * scale).ceil() as i32;
    let min_x = work.left - left;
    POINT {
        x: origin.x.clamp(min_x, (work.right - right).max(min_x)),
        y: origin.y.clamp(work.top, (work.bottom - bottom).max(work.top)),
    }
}

fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(handle: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(handle, (&mut info as *mut MONITORINFOEXW).cast()).as_bool() {
            let end = info.szDevice.iter().position(|&ch| ch == 0).unwrap_or(info.szDevice.len());
            let monitors = &mut *(data.0 as *mut Vec<Monitor>);
            monitors.push(Monitor {
                handle,
                rect: info.monitorInfo.rcMonitor,
                work: info.monitorInfo.rcWork,
                device: String::from_utf16_lossy(&info.szDevice[..end]),
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        true.into()
    }

    let mut result: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut result as *mut _ as isize));
    }
    result.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.device.cmp(&b.device)));
    result
}

fn selected_monitor<'a>(monitors: &'a [Monitor], device: Option<&str>) -> Option<&'a Monitor> {
    monitors.iter()
        .find(|m| Some(m.device.as_str()) == device)
        .or_else(|| monitors.iter().find(|m| m.primary))
}

fn fullscreen_on_island_monitor(island: HWND, floating_monitor: Option<HMONITOR>) -> bool {
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.is_invalid() || foreground == island || foreground == GetShellWindow()
            || foreground == GetDesktopWindow() || IsIconic(foreground).as_bool()
        {
            return false;
        }
        let style = GetWindowLongPtrW(foreground, GWL_STYLE) as u32;
        if IsZoomed(foreground).as_bool() && style & WS_CAPTION.0 != 0 {
            return false;
        }

        let mut bounds = RECT::default();
        let mut monitor = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let display = floating_monitor.unwrap_or_else(|| MonitorFromWindow(island, MONITOR_DEFAULTTONEAREST));
        GetWindowRect(foreground, &mut bounds).is_ok()
            && GetMonitorInfoW(display, &mut monitor).as_bool()
            && bounds.left <= monitor.rcMonitor.left
            && bounds.top <= monitor.rcMonitor.top
            && bounds.right >= monitor.rcMonitor.right
            && bounds.bottom >= monitor.rcMonitor.bottom
    }
}

/// A separate composition target lets the old graphics survive a failed DPI change.
fn create_gfx(parent: HWND, px_w: i32, px_h: i32, scale: f32) -> Result<(HWND, Gfx)> {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("Static"),
            None,
            WS_CHILD | WS_DISABLED,
            0,
            0,
            px_w,
            px_h,
            parent,
            None,
            None,
            None,
        )?;
        match Gfx::new(hwnd, px_w as u32, px_h as u32, scale) {
            Ok(gfx) => Ok((hwnd, gfx)),
            Err(err) => {
                let _ = DestroyWindow(hwnd);
                Err(err)
            }
        }
    }
}

struct App {
    hwnd: HWND,
    gfx_hwnd: HWND,
    gfx: Gfx,
    scale: f32,
    monitor: Option<String>,
    geometry: IslandGeometry,
    floating: Option<FloatingIsland>,
    island_press: Option<IslandPress>,
    always_on_top: bool,
    hide_in_fullscreen: bool,
    /// 0 = collapsed, 1 = expanded panel (drives the expanded content fade).
    expand: Spring,
    /// Notch size in DIPs; targets come from `update_targets`.
    width: Spring,
    height: Spring,
    /// 0..1 fade of the peek content.
    peek_t: Spring,
    page_shift: Spring,
    last_frame: Instant,
    animating: bool,
    /// Current TIMER_ANIM period: 1 ms while springs move, ~30 fps for ambient
    /// animation only (audio bars, mascot).
    anim_interval: u32,
    /// Last window region applied, to skip redundant SetWindowRgn calls.
    last_region: (i32, i32, i32, i32),
    runtime: Runtime,
    island_visible: bool,
    manual_hidden: bool,
    tray_registered: bool,
    hovering: bool,
    expand_on_hover: bool,
    opened_by_click: bool,
    keyboard: bool,
    pages: Vec<Box<dyn Page>>,
    /// Feature id of each entry in `pages` (same order).
    page_ids: Vec<&'static str>,
    current: usize,
    battery: Battery,
    minute: u16,
    mascot: Mascot,
    mascot_enabled: bool,
    mascot_timer: bool,
    mascot_last: Instant,
    waker: Waker,
    minimal: bool,
    updates_enabled: bool,
    update_countdown: u32,
    disabled: Vec<String>,
    widget_order: Vec<&'static str>,
    widgets_paused: bool,
    island_clock: bool,
    island_battery: bool,
    suspended_widgets: Vec<(&'static str, Box<dyn Page>)>,
    /// Index of the page whose live activity the collapsed notch shows.
    activity: Option<usize>,
    peeks: VecDeque<Peek>,
    /// The peek currently on screen (None once its time is up).
    peek: Option<Peek>,
    /// Last shown peek, kept for drawing while it fades out.
    peek_display: Option<Peek>,
    /// True while an OLE drag (files or a link) is over the notch.
    dragging: bool,
    /// True while a page asks to stay in view (`Page::keep_open`, e.g. a live match).
    pinned: bool,
    /// Page index of the Overview card under the cursor.
    card_hover: Option<usize>,
    /// Wheel notches accumulated on the Overview (trackpads send fractions).
    wheel_acc: f32,
    /// True while the Ctrl+Tab hotkeys are registered.
    hotkeys: bool,
    desktop_clock: Option<DesktopClock>,
    background: Background,
    appearance: Appearance,
    /// False until the user picked a background: the Overview then shows the
    /// one-time style picker instead of the cards.
    background_chosen: bool,
    /// Style tile under the cursor in the picker (previewed live).
    background_preview: Option<Background>,
    /// True while the picker was reopened from the Overview's style button.
    picker_open: bool,
    /// Page ids of the Overview cards in order (`None` = `DEFAULT_CARDS`).
    overview_cards: Option<Vec<String>>,
    /// True while the Overview shows the card editor instead of the cards.
    card_editing: bool,
    /// Editor chip under the cursor: (page index, cursor on its "move left" zone).
    chip_hover: Option<(usize, bool)>,
}

/// The Overview page itself has no content: the shell draws the other pages' cards.
struct OverviewPage;

impl Page for OverviewPage {
    fn title(&self) -> String {
        "Overview".to_string()
    }

    fn draw(&mut self, _ctx: &mut DrawCtx, _area: Rect) {}
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static PLACEMENT_PENDING: Cell<bool> = const { Cell::new(false) };
}

impl App {
    /// Panel rectangle in window DIPs for the current expansion.
    fn panel(&self) -> Rect {
        let (w, h) = (self.width.value.max(1.0), self.height.value.max(1.0));
        Rect::new(self.panel_left(w), 0.0, w, h)
    }

    fn panel_left(&self, width: f32) -> f32 {
        const EDGE_INSET: f32 = 12.0;
        match self.geometry.position {
            Position::Left => EDGE_INSET,
            Position::Center => (theme::WINDOW_W - width) / 2.0,
            Position::Right => theme::WINDOW_W - width - EDGE_INSET,
        }
    }

    /// Picks the notch size for the current state and animates toward it.
    fn update_targets(&mut self) {
        let (w, h) = if self.expand.target > 0.5 {
            (self.expanded_w(), theme::EXPANDED_H)
        } else if self.peek.is_some() {
            (theme::PEEK_W, theme::PEEK_H)
        } else {
            let (default_width, default_height) = if self.minimal {
                (theme::MINIMAL_W, theme::MINIMAL_H)
            } else {
                (theme::COLLAPSED_W, theme::COLLAPSED_H)
            };
            let bw = self.geometry.width.map_or(default_width, f32::from);
            let bh = self.geometry.height.map_or(default_height, f32::from);
            match self.activity.and_then(|i| self.pages.get(i)).and_then(|p| p.activity()) {
                Some(a) => (a.width.max(bw), bh.max(theme::COLLAPSED_H)),
                None => (bw, bh),
            }
        };
        let peek = if self.peek.is_some() && self.expand.target < 0.5 { 1.0 } else { 0.0 };
        if self.width.target != w || self.height.target != h || self.peek_t.target != peek {
            self.width.target = w;
            self.height.target = h;
            self.peek_t.target = peek;
            self.start_animation();
        }
    }

    /// Re-evaluates which page's live activity to show.
    fn refresh_activity(&mut self) {
        self.activity = self
            .pages
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.activity().map(|a| (i, a.priority)))
            .max_by_key(|&(_, priority)| priority)
            .map(|(i, _)| i);
        self.update_pin();
        self.update_targets();
        if self.activity_animating() {
            self.start_animation();
        }
    }

    /// Follows `Page::keep_open`: switch to that page and stay expanded while it
    /// asks, then collapse unless the user is still on the notch.
    fn update_pin(&mut self) {
        let want = self.pages.iter().position(|p| p.keep_open());
        match (want, self.pinned) {
            (Some(i), false) => {
                self.pinned = true;
                // Don't pull the page away from under someone typing.
                if !self.keyboard {
                    self.go_to(i);
                }
                self.set_expanded(true);
            }
            (None, true) => {
                self.pinned = false;
                // Peeks that queued up while expanded are stale (e.g. goals already
                // seen on the scoreboard); keep only the latest, such as "Full time".
                while self.peeks.len() > 1 {
                    self.peeks.pop_front();
                }
                if self.island_press.is_none() && !self.opened_by_click && !self.hovering
                    && !self.keyboard && !self.dragging && !self.cursor_inside()
                {
                    self.set_expanded(false);
                }
            }
            _ => {}
        }
    }

    fn activity_animating(&self) -> bool {
        if self.appearance.reduce_motion || !self.island_visible {
            return false;
        }
        self.expand.target < 0.5 && self.activity.is_some_and(|i| self.pages[i].activity_animating())
    }

    fn show_next_peek(&mut self) {
        if self.peek.is_some() || self.expand.target > 0.5 {
            return;
        }
        if let Some(p) = self.peeks.pop_front() {
            let ms = (p.seconds.clamp(1.0, 30.0) * 1000.0) as u32;
            self.peek_display = Some(p.clone());
            self.peek = Some(p);
            unsafe {
                SetTimer(self.hwnd, TIMER_PEEK, ms, None);
            }
            self.update_targets();
        }
    }

    fn on_peek_timer(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_PEEK);
        }
        self.peek = None;
        self.update_targets();
        self.show_next_peek();
    }

    fn on_commands(&mut self) {
        for cmd in worker::drain_commands() {
            match cmd {
                ShellCmd::Peek(p) if !self.widgets_paused => self.peeks.push_back(p),
                ShellCmd::Peek(_) => {}
                ShellCmd::ReloadSettings => self.reload_settings(),
            }
        }
        self.show_next_peek();
    }

    /// Applies settings.txt to the window and its pages.
    fn reload_settings(&mut self) {
        let settings = Settings::load();
        let first_load = self.pages.is_empty();
        self.mascot_enabled = settings.mascot;
        self.minimal = settings.minimal;
        self.updates_enabled = settings.check_for_updates;
        self.expand_on_hover = settings.expand_on_hover;
        let placement_changed = self.geometry.position != settings.geometry.position
            || self.geometry.top_margin != settings.geometry.top_margin
            || self.monitor != settings.monitor;
        self.geometry = settings.geometry;
        self.appearance = settings.appearance;
        self.appearance.reduce_motion |= settings.low_resource;
        if first_load { self.manual_hidden = !settings.runtime.show_on_launch; }
        if !self.runtime.island_enabled && settings.runtime.island_enabled { self.manual_hidden = false; }
        self.runtime = settings.runtime;
        let widgets_changed = self.widget_order != settings.widget_order || self.widgets_paused != settings.widgets_paused;
        self.widget_order = settings.widget_order;
        if settings.widgets_paused && !self.widgets_paused {
            self.peeks.clear();
            self.peek = None;
            self.peek_display = None;
            unsafe { let _ = KillTimer(self.hwnd, TIMER_PEEK); }
        }
        self.widgets_paused = settings.widgets_paused;
        self.island_clock = settings.island_clock && !self.widgets_paused;
        self.island_battery = settings.island_battery && !self.widgets_paused;
        if self.island_battery { self.battery = read_battery(); }
        self.monitor = settings.monitor;
        self.always_on_top = settings.always_on_top;
        self.hide_in_fullscreen = settings.hide_in_fullscreen;
        self.background_chosen = settings.background.is_some();
        self.background = settings.background.unwrap_or(Background::DEFAULT);
        self.background_preview = None;
        self.picker_open = false;
        self.overview_cards = settings.overview_cards;
        let show_desktop_clock = settings.desktop_clock && !self.widgets_paused;
        if show_desktop_clock && self.desktop_clock.is_none() {
            self.desktop_clock = DesktopClock::new().ok();
        } else if !show_desktop_clock {
            self.desktop_clock = None;
        }
        unsafe {
            if settings.hide_from_capture {
                if SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE).is_err() {
                    let _ = SetWindowDisplayAffinity(self.hwnd, WDA_MONITOR);
                }
            } else {
                let _ = SetWindowDisplayAffinity(self.hwnd, WDA_NONE);
            }
        }
        if settings.disabled != self.disabled || first_load || widgets_changed {
            let current_id = self.page_ids.get(self.current).copied();
            self.disabled = settings.disabled;
            let off = self.disabled.clone();
            let mut old: Vec<(&'static str, Box<dyn Page>)> = self.page_ids.drain(..).zip(self.pages.drain(..)).collect();
            self.suspended_widgets.retain(|(id, _)| !off.iter().any(|value| value == id));
            if self.widgets_paused {
                let mut kept = Vec::new();
                for (id, mut page) in old {
                    if id == "media" || id == pages::SETTINGS_ID {
                        kept.push((id, page));
                    } else if !off.iter().any(|value| value == id) && page.suspend() {
                        self.suspended_widgets.push((id, page));
                    }
                }
                old = kept;
            } else {
                old.append(&mut self.suspended_widgets);
            }
            let ordered: Vec<_> = std::iter::once("media").chain(self.widget_order.iter().copied()).collect();
            let features = pages::features(&ordered);
            let paused = self.widgets_paused;
            let (mut ids, mut built): (Vec<_>, Vec<_>) =
                pages::build(self.waker, &features, settings::FLAGS, settings::CHOICES,
                    |id| (!paused || id == "media") && !off.iter().any(|x| x == id), old)
                    .into_iter()
                    .unzip();
            if built.iter().any(|p| p.card_accent().is_some()) {
                ids.insert(0, OVERVIEW_ID);
                built.insert(0, Box::new(OverviewPage) as Box<dyn Page>);
            }
            self.page_ids = ids;
            self.pages = built;
            self.card_hover = None;
            // Stay on the same page if it still exists.
            self.current = current_id
                .and_then(|id| self.page_ids.iter().position(|x| *x == id))
                .unwrap_or(0)
                .min(self.pages.len() - 1);
            self.keyboard = false;
        }
        for page in &mut self.pages { page.settings_changed(); }
        self.refresh_activity();
        self.update_targets();
        if first_load {
            return;
        }
        self.sync_tray();
        dashboard::sync_preferences();
        self.guard_z_order();
        if placement_changed {
            self.reset_island_position();
        } else if !self.animating {
            self.redraw();
        }
        self.update_dashboard();
    }

    fn update_dashboard(&mut self) {
        if !dashboard::visible() { return; }
        dashboard::update(dashboard::Status {
            island: self.island_visible,
            media: self.pages.iter().find_map(|page| page.now_playing()).unwrap_or_default(),
            widgets: self.page_ids.iter().filter(|id| !matches!(**id, "overview" | "media" | "settings")).count()
                + usize::from(self.desktop_clock.is_some()) + usize::from(self.island_clock) + usize::from(self.island_battery),
            widgets_paused: self.widgets_paused,
            startup: startup_enabled(),
        });
    }

    fn set_setting(&mut self, key: &str, value: &str) {
        if settings::set(key, value).is_ok() {
            self.reload_settings();
        }
    }

    fn on_overview(&self) -> bool {
        self.page_ids.get(self.current) == Some(&OVERVIEW_ID)
    }

    /// Expanded panel width for the current page (the Overview is wider).
    fn expanded_w(&self) -> f32 {
        if self.on_overview() {
            theme::OVERVIEW_W
        } else {
            theme::EXPANDED_W
        }
    }

    fn place_window(&mut self) {
        let monitors = monitors();
        let floating_monitor = self.floating.as_ref().and_then(|floating|
            monitors.iter().find(|monitor| monitor.handle == floating.monitor));
        if floating_monitor.is_none() {
            self.floating = None;
        }
        if let Some(monitor) = floating_monitor.or_else(|| selected_monitor(&monitors, self.monitor.as_deref())) {
            let mut dpi_x = 0;
            let mut dpi_y = 0;
            unsafe {
                let dpi = GetDpiForMonitor(monitor.handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
                let requested = if dpi.is_ok() && dpi_x != 0 { dpi_x as f32 / 96.0 } else { self.scale };
                let work = monitor.work;
                let width = (work.right - work.left).max(1) as f32;
                let height = (work.bottom - work.top).max(1) as f32;
                let scale = requested.min(width / theme::WINDOW_W).min(height / theme::WINDOW_H);
                let replacement = if scale != self.scale {
                    let (px_w, px_h) = window_size(scale);
                    create_gfx(self.hwnd, px_w, px_h, scale).ok()
                } else {
                    None
                };
                let applied_scale = if replacement.is_some() { scale } else { self.scale };
                let (px_w, px_h) = window_size(applied_scale);
                let available_x = (work.right - work.left - px_w).max(0);
                let preset_x = work.left + match self.geometry.position {
                    Position::Left => 0,
                    Position::Center => available_x / 2,
                    Position::Right => available_x,
                } + dev_offset_x();
                let preset_y = work.top + (f32::from(self.geometry.top_margin) * applied_scale).round()
                    .min((work.bottom - work.top - px_h).max(0) as f32) as i32;
                let panel = self.panel();
                let origin = if let Some(floating) = &mut self.floating {
                    floating.work = work;
                    if applied_scale != self.scale {
                        if let Some(press) = self.island_press.filter(|press| press.moving) {
                            let mut cursor = POINT::default();
                            if GetCursorPos(&mut cursor).is_ok() {
                                floating.origin = press.origin_at(cursor, applied_scale);
                            }
                        }
                    }
                    floating_origin(floating.origin, work, panel, applied_scale)
                } else {
                    POINT { x: preset_x, y: preset_y }
                };
                let moved = SetWindowPos(self.hwnd, None, origin.x, origin.y, px_w, px_h, SWP_NOACTIVATE | SWP_NOZORDER);
                if let Some((hwnd, gfx)) = replacement {
                    if moved.is_ok() {
                        let old_hwnd = std::mem::replace(&mut self.gfx_hwnd, hwnd);
                        self.gfx = gfx;
                        self.scale = scale;
                        self.last_region = (0, 0, 0, 0);
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        let _ = DestroyWindow(old_hwnd);
                    } else {
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
        }
        self.update_region();
        self.redraw();
    }

    fn reset_island_position(&mut self) {
        self.end_island_press(false);
        self.floating = None;
        self.place_window();
    }

    fn move_floating(&self) {
        let Some(floating) = &self.floating else { return };
        let origin = floating_origin(floating.origin, floating.work, self.panel(), self.scale);
        let mut bounds = RECT::default();
        unsafe {
            if GetWindowRect(self.hwnd, &mut bounds).is_ok()
                && (bounds.left != origin.x || bounds.top != origin.y)
            {
                let _ = SetWindowPos(self.hwnd, None, origin.x, origin.y, 0, 0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
            }
        }
    }

    /// The fully expanded panel, used to lay out expanded content.
    fn expanded_panel(&self) -> Rect {
        let w = self.expanded_w();
        Rect::new(self.panel_left(w), 0.0, w, theme::EXPANDED_H)
    }

    fn body(&self) -> Rect {
        let p = self.expanded_panel();
        if self.on_overview() {
            // No arrows on the Overview: the card row uses the full width.
            Rect::new(p.x + theme::CARD_INSET, p.y + theme::BODY.y, p.w - 2.0 * theme::CARD_INSET, theme::BODY.h)
        } else {
            theme::BODY.offset(p.x, p.y)
        }
    }

    /// Page indices of the Overview cards in the user's order (enabled pages
    /// that have a card, at most `MAX_CARDS`).
    fn selected_cards(&self) -> Vec<usize> {
        let ids: Vec<&str> = match &self.overview_cards {
            Some(list) => list.iter().map(String::as_str).collect(),
            None => DEFAULT_CARDS.to_vec(),
        };
        let mut out = Vec::new();
        for id in ids {
            if let Some(i) = self.page_ids.iter().position(|x| *x == id) {
                if self.pages[i].card_accent().is_some() && !out.contains(&i) {
                    out.push(i);
                }
            }
        }
        out.truncate(MAX_CARDS);
        out
    }

    /// Saves a new card list (page indices in order).
    fn save_cards(&mut self, cards: &[usize]) {
        let value = cards.iter().map(|&i| self.page_ids[i]).collect::<Vec<_>>().join(",");
        // An empty value still counts as "chosen" (no cards), unlike a missing key.
        self.set_setting(settings::CARDS_KEY, if value.is_empty() { "-" } else { &value });
    }

    /// Overview cards: (page index, card rect) in display order, scaled to fit the body.
    fn card_layout(&self) -> Vec<(usize, Rect)> {
        let cards: Vec<(usize, f32)> = self
            .selected_cards()
            .into_iter()
            .map(|i| {
                let w = CARD_WIDTHS.iter().find(|(id, _)| *id == self.page_ids[i]).map_or(OTHER_CARD_W, |(_, w)| *w);
                (i, w)
            })
            .collect();
        if cards.is_empty() {
            return Vec::new();
        }
        let body = self.body();
        let gaps = theme::CARD_GAP * (cards.len() as f32 - 1.0);
        let total: f32 = cards.iter().map(|(_, w)| w).sum();
        let k = ((body.w - gaps) / total).max(0.0);
        let mut x = body.x;
        cards
            .into_iter()
            .map(|(i, w)| {
                let r = Rect::new(x, body.y, w * k, body.h);
                x += w * k + theme::CARD_GAP;
                (i, r)
            })
            .collect()
    }

    /// Mouse input on the Overview: hover and clicks go to the card under the
    /// cursor (a click the card doesn't handle opens its page); the wheel
    /// switches pages.
    /// The background picker replaces the Overview cards until a style is
    /// chosen, and again while reopened from the style button.
    fn picker_visible(&self) -> bool {
        self.on_overview() && (!self.background_chosen || self.picker_open)
    }

    /// Round "style" button at the Overview header's right end.
    fn style_button(&self) -> Rect {
        let p = self.expanded_panel();
        Rect::new(p.right() - 14.0 - 24.0, (theme::HEADER_H - 22.0) / 2.0 + 1.0, 24.0, 22.0)
    }

    /// "Edit cards" button, left of the style button.
    fn edit_button(&self) -> Rect {
        self.style_button().offset(-30.0, 0.0)
    }

    fn editor_visible(&self) -> bool {
        self.on_overview() && self.card_editing && !self.picker_visible()
    }

    /// Card editor chips: every enabled page that has a card, in page order.
    fn editor_chips(&self) -> Vec<Chip> {
        let body = self.body();
        let selected = self.selected_cards();
        let per_row = (((body.w + CHIP_GAP) / (CHIP_W + CHIP_GAP)).floor() as usize).max(1);
        let candidates: Vec<usize> = (0..self.pages.len()).filter(|&i| self.pages[i].card_accent().is_some()).collect();
        let rows = candidates.len().div_ceil(per_row).max(1);
        let top = body.y + 18.0;
        candidates
            .iter()
            .enumerate()
            .map(|(n, &i)| {
                let (row, col) = (n / per_row, n % per_row);
                let in_row = if row + 1 == rows { candidates.len() - row * per_row } else { per_row };
                let row_w = in_row as f32 * CHIP_W + (in_row as f32 - 1.0) * CHIP_GAP;
                let x = body.center().x - row_w / 2.0 + col as f32 * (CHIP_W + CHIP_GAP);
                Chip {
                    page: i,
                    rect: Rect::new(x, top + row as f32 * (CHIP_H + CHIP_GAP), CHIP_W, CHIP_H),
                    title: self.pages[i].title(),
                    accent: self.pages[i].card_accent().unwrap_or(theme::ACCENT),
                    position: selected.iter().position(|&s| s == i),
                }
            })
            .collect()
    }

    /// Editor input: click a chip to add/remove its card, click a selected
    /// chip's arrow to move it one place left.
    fn editor_mouse(&mut self, ev: Mouse) -> bool {
        let pt = match ev {
            Mouse::Move(p) | Mouse::Down(p) => Some(p),
            Mouse::Leave => None,
            _ => return false,
        };
        let chips = self.editor_chips();
        let hit = pt.and_then(|p| {
            chips.iter().find(|c| c.rect.contains(p)).map(|c| {
                let on_move = c.position.is_some_and(|pos| pos > 0) && p.x >= c.rect.right() - CHIP_MOVE_W;
                (c.page, on_move)
            })
        });
        if let (Mouse::Down(_), Some((page, on_move))) = (ev, hit) {
            let mut cards = self.selected_cards();
            match cards.iter().position(|&i| i == page) {
                Some(pos) if on_move => cards.swap(pos, pos - 1),
                Some(pos) => {
                    cards.remove(pos);
                }
                None if cards.len() < MAX_CARDS => cards.push(page),
                None => return false,
            }
            self.save_cards(&cards);
            return true;
        }
        let changed = hit != self.chip_hover;
        self.chip_hover = hit;
        changed
    }

    fn picker_tiles(&self) -> Vec<(Background, Rect)> {
        let body = self.body();
        let (w, h, gap) = (150.0, 54.0, 12.0);
        let count = Background::ALL.len() as f32;
        let total = w * count + gap * (count - 1.0);
        let x0 = body.center().x - total / 2.0;
        let y = body.bottom() - h - 2.0;
        Background::ALL.into_iter().enumerate()
            .map(|(i, style)| (style, Rect::new(x0 + i as f32 * (w + gap), y, w, h)))
            .collect()
    }

    /// Picker input: hovering a tile previews it on the real panel, a click saves it.
    fn picker_mouse(&mut self, ev: Mouse) -> bool {
        let pt = match ev {
            Mouse::Move(p) | Mouse::Down(p) => Some(p),
            Mouse::Leave => None,
            _ => return false,
        };
        let hit = pt.and_then(|p| self.picker_tiles().into_iter().find(|(_, r)| r.contains(p)).map(|(style, _)| style));
        if let (Mouse::Down(_), Some(style)) = (ev, hit) {
            // Also closes a reopened picker (reload_settings clears picker_open).
            self.set_setting(settings::BACKGROUND_KEY, style.key());
            return true;
        }
        let changed = hit != self.background_preview;
        self.background_preview = hit;
        changed
    }

    fn overview_mouse(&mut self, ev: Mouse) -> bool {
        if self.picker_visible() && !matches!(ev, Mouse::Wheel(..)) {
            return self.picker_mouse(ev);
        }
        if self.editor_visible() && !matches!(ev, Mouse::Wheel(..)) {
            return self.editor_mouse(ev);
        }
        let cards = self.card_layout();
        let pt = match ev {
            Mouse::Move(p) | Mouse::Down(p) | Mouse::Up(p) | Mouse::DoubleClick(p) | Mouse::Wheel(p, _) => Some(p),
            Mouse::Leave => None,
        };
        let hit = pt.and_then(|p| cards.iter().find(|(_, r)| r.contains(p)).copied());
        let mut redraw = false;
        let hover = hit.map(|(i, _)| i);
        if hover != self.card_hover {
            if let Some((old, r)) = self.card_hover.and_then(|o| cards.iter().find(|(i, _)| *i == o).copied()) {
                let _ = self.pages[old].on_card_mouse(Mouse::Leave, card_content(r));
            }
            self.card_hover = hover;
            redraw = true;
        }
        if let Mouse::Wheel(_, delta) = ev {
            self.wheel_acc += delta;
            if self.wheel_acc.abs() >= 1.0 {
                let step = if self.wheel_acc < 0.0 { 1 } else { -1 };
                self.wheel_acc = 0.0;
                self.step_page(step);
            }
            return true;
        }
        let Some((i, r)) = hit else { return redraw };
        match self.pages[i].on_card_mouse(ev, card_content(r)) {
            Some(changed) => redraw | changed,
            None => {
                if matches!(ev, Mouse::Down(_)) {
                    self.go_to(i);
                }
                redraw
            }
        }
    }

    /// Moves `step` pages forward/back, wrapping around.
    fn step_page(&mut self, step: isize) {
        let n = self.pages.len() as isize;
        if n > 0 {
            self.go_to((self.current as isize + step).rem_euclid(n) as usize);
        }
    }

    /// Ctrl+Tab hotkeys exist only while the cursor is on the notch, so other
    /// apps keep their own Ctrl+Tab the rest of the time.
    fn set_page_hotkeys(&mut self, on: bool) {
        if on == self.hotkeys {
            return;
        }
        self.hotkeys = on;
        unsafe {
            if on {
                let tab = VK_TAB.0 as u32;
                let _ = RegisterHotKey(self.hwnd, HOTKEY_NEXT, MOD_CONTROL | MOD_NOREPEAT, tab);
                let _ = RegisterHotKey(self.hwnd, HOTKEY_PREV, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, tab);
            } else {
                let _ = UnregisterHotKey(self.hwnd, HOTKEY_NEXT);
                let _ = UnregisterHotKey(self.hwnd, HOTKEY_PREV);
            }
        }
    }

    fn on_hotkey(&mut self, id: i32) {
        if !self.is_expanded() || self.keyboard {
            return;
        }
        self.step_page(if id == HOTKEY_PREV { -1 } else { 1 });
        if !self.animating {
            self.redraw();
        }
    }

    fn is_expanded(&self) -> bool {
        self.expand.target > 0.5 && self.expand.value > 0.85
    }

    fn update_region(&mut self) {
        let p = self.panel();
        let style = self.background_preview.unwrap_or(self.background);
        let pad = if self.appearance.glass && style == Background::Translucent { 6.0 } else { 1.0 };
        let s = self.scale;
        let left = ((p.x - pad) * s).floor() as i32;
        let right = ((p.right() + pad) * s).ceil() as i32;
        let bottom = ((p.bottom() + pad + 1.0) * s).ceil() as i32;
        let diameter = (2.0 * (capsule_radius(p.h, self.expand.value) + pad) * s).round() as i32;
        let bounds = (left, right, bottom, diameter);
        // SetWindowRgn makes DWM recompose the window; skip it when nothing changed
        // (ambient animations redraw every frame without resizing).
        if bounds == self.last_region {
            return;
        }
        unsafe {
            let rgn = CreateRoundRectRgn(left, 0, right + 1, bottom + 1, diameter, diameter);
            if !rgn.is_invalid() {
                if SetWindowRgn(self.hwnd, rgn, true) == 0 {
                    let _ = DeleteObject(rgn);
                } else {
                    self.last_region = bounds;
                }
            }
        }
    }

    /// Runs the animation timer at `interval_ms` (re-arming it if the period changes).
    fn set_anim_interval(&mut self, interval_ms: u32) {
        if self.anim_interval != interval_ms {
            self.anim_interval = interval_ms;
            unsafe {
                SetTimer(self.hwnd, TIMER_ANIM, interval_ms, None);
            }
        }
    }

    fn guard_z_order(&mut self) {
        let visible = self.runtime.island_enabled && !self.manual_hidden
            && !(self.hide_in_fullscreen && fullscreen_on_island_monitor(self.hwnd, self.floating.as_ref().map(|floating| floating.monitor)));
        if visible != self.island_visible {
            self.island_visible = visible;
            unsafe {
                let _ = ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
            if visible {
                self.redraw();
            } else {
                self.end_island_press(false);
                self.hovering = false;
                self.dismiss(false);
            }
        }
        unsafe {
            let is_topmost = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            if is_topmost != self.always_on_top {
                let _ = SetWindowPos(
                    self.hwnd,
                    if self.always_on_top { HWND_TOPMOST } else { HWND_NOTOPMOST },
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
        self.sync_mascot_timer();
    }

    fn sync_mascot_timer(&mut self) {
        let needed = self.island_visible && self.mascot_enabled && !self.widgets_paused && !self.appearance.reduce_motion;
        if needed == self.mascot_timer { return; }
        unsafe {
            if needed {
                self.mascot_timer = SetTimer(self.hwnd, TIMER_MASCOT, 500, None) != 0;
            } else {
                let _ = KillTimer(self.hwnd, TIMER_MASCOT);
                self.mascot_timer = false;
            }
        }
    }

    fn sync_tray(&mut self) {
        if self.runtime.show_tray && !self.tray_registered {
            self.tray_registered = add_tray_icon(self.hwnd);
        } else if !self.runtime.show_tray && self.tray_registered {
            remove_tray_icon(self.hwnd);
            self.tray_registered = false;
        }
    }

    fn toggle_island(&mut self) {
        if !self.runtime.island_enabled {
            self.set_setting("island_enabled", "1");
        } else {
            self.manual_hidden = !self.manual_hidden;
            self.guard_z_order();
            self.update_dashboard();
        }
    }

    fn start_animation(&mut self) {
        if !self.animating {
            self.animating = true;
            self.last_frame = Instant::now();
        }
        self.set_anim_interval(1);
    }

    fn set_expanded(&mut self, expanded: bool) {
        let target = if expanded { 1.0 } else { 0.0 };
        if self.expand.target != target {
            self.expand.target = target;
            island_input::watch(expanded.then_some(self.hwnd));
            self.start_animation();
        }
        self.update_targets();
        if !expanded {
            self.opened_by_click = false;
            self.picker_open = false;
            self.card_editing = false;
            self.background_preview = None;
            self.set_page_hotkeys(false);
            self.show_next_peek();
        }
    }

    fn dismiss(&mut self, escape: bool) {
        if self.expand.target <= 0.5 {
            return;
        }
        if self.keyboard {
            let page = &mut self.pages[self.current];
            if escape {
                page.on_key(VK_ESCAPE.0);
            }
            page.on_focus_lost();
            self.keyboard = false;
        }
        self.set_expanded(false);
    }

    fn go_to(&mut self, index: usize) {
        if index == self.current || index >= self.pages.len() {
            return;
        }
        let direction = if index > self.current { 1.0 } else { -1.0 };
        self.current = index;
        self.card_hover = None;
        self.picker_open = false;
        self.card_editing = false;
        self.background_preview = None;
        self.page_shift.snap(direction);
        self.page_shift.target = 0.0;
        // The Overview is wider than the other pages.
        self.update_targets();
        self.start_animation();
    }

    fn step_animation(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(1.0 / 30.0);
        self.last_frame = now;
        let (a, b, c) = if self.appearance.reduce_motion || !self.island_visible {
            for spring in [&mut self.expand, &mut self.width, &mut self.height, &mut self.peek_t, &mut self.page_shift] {
                spring.snap(spring.target);
            }
            (false, false, false)
        } else {
            let size = self.expand.step(dt) | self.width.step(dt) | self.height.step(dt) | self.peek_t.step(dt);
            (size, self.page_shift.step(dt), self.step_mascot())
        };
        let d = self.activity_animating();
        self.redraw();
        if !a && !b && !c && !d {
            self.animating = false;
            self.anim_interval = 0;
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_ANIM);
            }
        } else if !a && !b {
            // Only ambient animation left: 30 fps is plenty and saves CPU.
            self.set_anim_interval(33);
        }
    }

    fn redraw(&mut self) {
        if !self.island_visible {
            return;
        }
        self.move_floating();
        self.update_region();
        let panel = self.panel();
        let t = self.expand.value;
        let radius = capsule_radius(panel.h, t);
        let requested_bg = self.background_preview.unwrap_or(self.background);
        let shown_bg = if self.appearance.glass { requested_bg } else { Background::Solid };
        let glass = shown_bg != Background::Solid;
        let opacity = if glass {
            self.appearance.opacity.map_or(shown_bg.opacity(), |value| f32::from(value) / 100.0)
        } else {
            1.0
        };
        let bg_alpha = ada_core::anim::lerp(opacity.max(0.89), opacity, t.clamp(0.0, 1.0));
        let (glow, reduce_motion) = (self.appearance.glow && glass, self.appearance.reduce_motion);
        let accent = match self.appearance.accent {
            Accent::Cyan => Color::rgba(0.36, 0.86, 0.98, 1.0),
            Accent::Blue => Color::rgba(0.43, 0.64, 1.0, 1.0),
            Accent::Violet => Color::rgba(0.72, 0.60, 1.0, 1.0),
        };
        let peek_t = self.peek_t.value;
        let activity = self.activity;
        let minimal = self.minimal;
        let peek = self.peek_display.as_ref();
        let expanded_panel = self.expanded_panel();
        let body = self.body();
        let page_shift = self.page_shift.value;
        let battery = &self.battery;
        let show_battery = self.island_battery;
        let show_clock = self.island_clock;
        let current = self.current;
        let page_count = self.pages.len();
        let title = self.pages[current].title();
        let overview = self.on_overview();
        let cards = if overview { self.card_layout() } else { Vec::new() };
        let card_hover = self.card_hover;
        let calendar = self.page_ids.iter().position(|x| *x == "calendar");
        let weather = self.page_ids.iter().position(|x| *x == "weather");
        let picker = self.picker_visible();
        let style_button = overview.then(|| self.style_button());
        let edit_button = overview.then(|| self.edit_button());
        let editing = self.editor_visible();
        let chips = if editing { self.editor_chips() } else { Vec::new() };
        let chip_hover = self.chip_hover;
        // The calendar card shows the weather in its corner unless weather has its own card.
        let weather_has_card = weather.is_some_and(|w| cards.iter().any(|(i, _)| *i == w));
        let picker_tiles = if picker { self.picker_tiles() } else { Vec::new() };
        let mascot = &self.mascot;
        let pages = &mut self.pages;

        let _ = self.gfx.frame(|ctx| {
            if shown_bg == Background::Translucent {
                let shadow = Rect::new(panel.x - 4.0, panel.y + 2.0, panel.w + 8.0, panel.h + 3.0);
                ctx.fill_rect(shadow, radius + 3.0, Color::rgba(0.0, 0.0, 0.0, 0.19));
            }
            let base = Color::rgba(0.035, 0.044, 0.064, bg_alpha);
            if shown_bg == Background::Glass {
                // A window-wide DWM acrylic backdrop shows through the transparent
                // margins of this composition surface. Keep the tint on the capsule.
                ctx.fill_rect_gradient(panel, radius, Point { x: panel.x, y: panel.y },
                    Point { x: panel.x, y: panel.bottom() },
                    &[(0.0, Color::rgba(0.16, 0.18, 0.22, bg_alpha)), (0.62, base), (1.0, base)]);
            } else {
                ctx.fill_rect(panel, radius, base);
            }
            ctx.stroke_rect(panel, radius, accent.with_alpha(if glass { 0.26 } else { 0.16 }), 1.0, false);

            let st = unsafe { GetLocalTime() };
            let clock = format!("{:02}:{:02}", st.wHour, st.wMinute);

            let collapsed_alpha = (1.0 - t / 0.45).clamp(0.0, 1.0) * (1.0 - peek_t / 0.45).clamp(0.0, 1.0);
            if collapsed_alpha > 0.01 {
                ctx.push_clip(panel);
                ctx.opacity = collapsed_alpha;
                if let Some(i) = activity {
                    pages[i].draw_activity(ctx, panel);
                } else {
                    let visibility = if reduce_motion { 0.0 } else {
                        mascot.draw(ctx, panel);
                        mascot.visibility()
                    };
                    ctx.opacity = collapsed_alpha * (1.0 - visibility);
                    let indicator = Point { x: panel.right() - 17.0, y: panel.center().y };
                    if glow {
                        ctx.glow_ellipse(indicator, 10.0, 10.0, accent.with_alpha(0.31), accent.with_alpha(0.0));
                    }
                    ctx.fill_circle(indicator, 2.4, accent);
                    if !minimal {
                        if show_battery { draw_battery(ctx, Point { x: panel.x + 18.0, y: panel.h / 2.0 }, battery); }
                        if show_clock { ctx.text(&clock, panel, TextStyle::new(13.5, Weight::Bold, theme::TEXT).align(Align::Center)); }
                    }
                }
                ctx.pop_clip();
            }

            if let (Some(p), true) = (peek, peek_t > 0.4 && t < 0.5) {
                ctx.push_clip(panel);
                ctx.opacity = ((peek_t - 0.4) / 0.6).clamp(0.0, 1.0) * (1.0 - t * 2.0).clamp(0.0, 1.0);
                draw_peek(ctx, panel, p);
                ctx.pop_clip();
            }

            if t > 0.55 {
                ctx.push_clip(panel);
                let alpha = ((t - 0.55) / 0.45).clamp(0.0, 1.0);
                ctx.opacity = alpha;
                let p = expanded_panel;
                let header = Rect::new(p.x, 0.0, p.w, theme::HEADER_H);

                ctx.text(&title, Rect::new(p.x + 14.0, 0.0, 110.0, theme::HEADER_H), TextStyle::new(14.5, Weight::Bold, theme::TEXT));

                let date = format!(
                    "{} {} {} {}",
                    DAYS[st.wDayOfWeek as usize % 7],
                    st.wDay,
                    MONTHS[(st.wMonth as usize).saturating_sub(1) % 12],
                    st.wYear
                );
                let date_style = TextStyle::new(12.5, Weight::Regular, theme::TEXT);
                let clock_style = TextStyle::new(13.5, Weight::Bold, theme::TEXT);
                let date_w = if show_clock { ctx.measure_text(&date, &date_style) } else { 0.0 };
                let clock_w = if show_clock { ctx.measure_text(&clock, &clock_style) } else { 0.0 };
                let group_w = if show_battery { 24.0 } else { 0.0 } + if show_clock { date_w + 10.0 + clock_w } else { 0.0 };
                let mut x = header.center().x - group_w / 2.0;
                if show_battery { draw_battery(ctx, Point { x: x + 8.0, y: header.h / 2.0 }, battery); x += 24.0; }
                if show_clock {
                    ctx.text(&date, Rect::new(x, 0.0, date_w + 2.0, header.h), date_style);
                    ctx.text(&clock, Rect::new(x + date_w + 10.0, 0.0, clock_w + 2.0, header.h), clock_style);
                }

                // Overview: style (background) button at the top-right.
                if let Some(b) = style_button {
                    let fill = if picker { theme::CARD_HOVER } else { theme::CARD };
                    ctx.fill_rect(b, b.h / 2.0, fill);
                    ctx.text("\u{E790}", b, TextStyle::icon(11.0, theme::TEXT));
                }
                if let Some(b) = edit_button {
                    let fill = if editing { theme::CARD_HOVER } else { theme::CARD };
                    ctx.fill_rect(b, b.h / 2.0, fill);
                    ctx.text("\u{E70F}", b, TextStyle::icon(11.0, theme::TEXT));
                }

                // Arrows (the Overview uses the wheel, dots and card clicks instead).
                let cy = body.center().y;
                let arrows = [(p.x + theme::ARROW_INSET, "\u{E76B}"), (p.right() - theme::ARROW_INSET, "\u{E76C}")];
                for (cx, glyph) in arrows.into_iter().filter(|_| !overview) {
                    let c = Point { x: cx, y: cy };
                    ctx.fill_circle(c, theme::ARROW_RADIUS, theme::CARD_HOVER);
                    let r = Rect::new(cx - 10.0, cy - 10.0, 20.0, 20.0);
                    ctx.text(glyph, r, TextStyle::icon(9.0, theme::TEXT));
                }

                // Page dots.
                let total_w = (page_count as f32 - 1.0) * (theme::DOT_SIZE + theme::DOT_GAP) + theme::DOT_ACTIVE_W;
                let mut dx = p.center().x - total_w / 2.0;
                for i in 0..page_count {
                    let (w, color) = if i == current {
                        (theme::DOT_ACTIVE_W, theme::TEXT)
                    } else {
                        (theme::DOT_SIZE, theme::TEXT_FAINT)
                    };
                    let r = Rect::new(dx, theme::DOTS_Y - theme::DOT_SIZE / 2.0, w, theme::DOT_SIZE);
                    ctx.fill_rect(r, theme::DOT_SIZE / 2.0, color);
                    dx += w + theme::DOT_GAP;
                }

                // Current page, sliding in during page changes.
                ctx.opacity = alpha * (1.0 - page_shift.abs()).clamp(0.0, 1.0);
                let dx = page_shift * theme::PAGE_SLIDE;
                if picker {
                    draw_picker(ctx, body.offset(dx, 0.0), &picker_tiles, shown_bg, dx);
                } else if editing {
                    draw_editor(ctx, body.offset(dx, 0.0), &chips, chip_hover, dx);
                } else if overview && cards.is_empty() {
                    let hint = "No cards yet. Click \u{270E} at the top right to add some.";
                    ctx.text(hint, body, TextStyle::new(12.0, Weight::Regular, theme::TEXT_DIM).align(Align::Center));
                } else if overview {
                    for &(i, r) in &cards {
                        let r = r.offset(dx, 0.0);
                        let accent = pages[i].card_accent().unwrap_or(theme::ACCENT);
                        draw_card_background(ctx, r, accent, card_hover == Some(i));
                        let content = card_content(r);
                        ctx.push_clip(r);
                        pages[i].draw_card(ctx, content);
                        if let (Some(c), Some(w)) = (calendar, weather) {
                            if c == i && !weather_has_card {
                                let band = Rect::new(content.right() - 72.0, content.y, 72.0, 22.0);
                                pages[w].draw_summary(ctx, band);
                            }
                        }
                        ctx.pop_clip();
                    }
                } else {
                    let area = body.offset(dx, 0.0);
                    ctx.push_clip(body);
                    pages[current].draw(ctx, area);
                    ctx.pop_clip();
                }
                ctx.pop_clip();
            }
        });
    }

    fn arrow_hit(&self, pt: Point) -> Option<isize> {
        if self.on_overview() {
            return None;
        }
        let p = self.expanded_panel();
        let cy = self.body().center().y;
        let hit = |cx: f32| (pt.x - cx).hypot(pt.y - cy) <= theme::ARROW_RADIUS + 6.0;
        if hit(p.x + theme::ARROW_INSET) {
            Some(-1)
        } else if hit(p.right() - theme::ARROW_INSET) {
            Some(1)
        } else {
            None
        }
    }

    fn dot_hit(&self, pt: Point) -> Option<usize> {
        if (pt.y - theme::DOTS_Y).abs() > 7.0 {
            return None;
        }
        let n = self.pages.len();
        let total_w = (n as f32 - 1.0) * (theme::DOT_SIZE + theme::DOT_GAP) + theme::DOT_ACTIVE_W;
        let mut x = self.expanded_panel().center().x - total_w / 2.0;
        for i in 0..n {
            let w = if i == self.current { theme::DOT_ACTIVE_W } else { theme::DOT_SIZE };
            if pt.x >= x - theme::DOT_GAP / 2.0 && pt.x < x + w + theme::DOT_GAP / 2.0 {
                return Some(i);
            }
            x += w + theme::DOT_GAP;
        }
        None
    }

    fn page_mouse(&mut self, ev: Mouse) -> bool {
        if self.on_overview() {
            return self.overview_mouse(ev);
        }
        let area = self.body();
        let mut host = Host { hwnd: self.hwnd, want_keyboard: false };
        let redraw = self.pages[self.current].on_mouse(ev, area, &mut host);
        if host.want_keyboard && !self.keyboard {
            self.keyboard = true;
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(self.hwnd);
            }
        } else if self.keyboard && !self.pages[self.current].editing() {
            // The page finished editing through a click (e.g. committed by clicking elsewhere).
            self.keyboard = false;
        }
        redraw
    }

    fn track_leave(&self) {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd,
            dwHoverTime: 0,
        };
        unsafe {
            let _ = TrackMouseEvent(&mut tme);
        }
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() || !ScreenToClient(self.hwnd, &mut pt).as_bool() {
                return false;
            }
        }
        self.panel().contains(Point { x: pt.x as f32 / self.scale, y: pt.y as f32 / self.scale })
    }

    fn on_mouse_move(&mut self, pt: Point) {
        if self.island_press.is_some() {
            self.move_island_press();
            return;
        }
        if !self.hovering {
            self.hovering = true;
            self.track_leave();
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_COLLAPSE);
            }
            if self.expand_on_hover {
                self.set_expanded(true);
            }
        }
        if self.expand.target > 0.5 {
            self.set_page_hotkeys(true);
        }
        if self.is_expanded() && self.page_mouse(Mouse::Move(pt)) && !self.animating {
            self.redraw();
        }
    }

    /// Windows also posts WM_MOUSELEAVE on clicks and window-region changes
    /// while the cursor is still inside, so collapsing waits briefly and then
    /// re-checks the real cursor position.
    fn on_mouse_leave(&mut self) {
        if self.island_press.is_some() { return; }
        self.hovering = false;
        let redraw = self.page_mouse(Mouse::Leave);
        unsafe {
            SetTimer(self.hwnd, TIMER_COLLAPSE, 250, None);
        }
        if redraw && !self.animating {
            self.redraw();
        }
    }

    fn on_collapse_timer(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_COLLAPSE);
        }
        if self.cursor_inside() {
            self.hovering = true;
            self.track_leave();
            return;
        }
        self.set_page_hotkeys(false);
        if self.island_press.is_none() && !self.opened_by_click && !self.keyboard && !self.dragging
            && !self.pinned && !self.pages[self.current].editing()
        {
            self.set_expanded(false);
        }
    }

    fn begin_island_press(&mut self, pt: Point) -> bool {
        let collapsed = self.expand.target <= 0.5;
        let expanded = self.expanded_panel();
        let title = Rect::new(expanded.x, 0.0, 124.0, theme::HEADER_H);
        if !self.panel().contains(pt) || !(collapsed || (self.is_expanded() && title.contains(pt))) {
            return false;
        }
        let mut cursor = POINT::default();
        unsafe {
            if GetCursorPos(&mut cursor).is_err() { return false; }
            let _ = SetCapture(self.hwnd);
            if GetCapture() != self.hwnd { return false; }
            let _ = KillTimer(self.hwnd, TIMER_COLLAPSE);
            // A non-activating window can miss mouse messages when the pointer
            // jumps beyond its region. Track the pointer while the button is held.
            if primary_button_down() { SetTimer(self.hwnd, TIMER_ISLAND_PRESS, 16, None); }
        }
        self.island_press = Some(IslandPress { start: cursor, grab: pt, moving: false, opens_on_click: collapsed });
        true
    }

    fn move_island_press(&mut self) {
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
            self.move_island_press_to(cursor);
        }
    }

    fn move_island_press_to(&mut self, cursor: POINT) {
        let Some(mut press) = self.island_press else { return };
        unsafe {
            if !press.moving
                && (cursor.x - press.start.x).abs() < GetSystemMetrics(SM_CXDRAG).max(1)
                && (cursor.y - press.start.y).abs() < GetSystemMetrics(SM_CYDRAG).max(1)
            {
                return;
            }
        }
        press.moving = true;
        self.island_press = Some(press);
        let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
        let origin = press.origin_at(cursor, self.scale);
        if let Some(floating) = self.floating.as_mut().filter(|floating| floating.monitor == monitor) {
            if floating.origin.x == origin.x && floating.origin.y == origin.y { return; }
            floating.origin = origin;
            self.move_floating();
        } else {
            self.floating = Some(FloatingIsland { monitor, origin, work: RECT::default() });
            self.place_window();
        }
    }

    fn poll_island_press(&mut self) {
        if primary_button_down() {
            self.move_island_press();
        } else {
            self.end_island_press(true);
        }
    }

    fn end_island_press(&mut self, click: bool) -> bool {
        let Some(press) = self.island_press.take() else { return false };
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_ISLAND_PRESS);
            if GetCapture() == self.hwnd { let _ = ReleaseCapture(); }
        }
        if click && !press.moving && press.opens_on_click {
            self.on_button(press.grab, true, false);
        }
        self.hovering = self.cursor_inside();
        if self.hovering {
            self.track_leave();
        } else if self.island_visible {
            unsafe { SetTimer(self.hwnd, TIMER_COLLAPSE, 250, None); }
        }
        true
    }

    fn on_button(&mut self, pt: Point, down: bool, double: bool) {
        if down && self.expand.target <= 0.5 && self.panel().contains(pt) {
            self.opened_by_click = true;
            self.set_expanded(true);
            return;
        }
        if !self.is_expanded() {
            return;
        }
        if down {
            if self.on_overview() && self.edit_button().contains(pt) {
                self.card_editing = !self.card_editing;
                self.picker_open = false;
                self.chip_hover = None;
                if !self.animating {
                    self.redraw();
                }
                return;
            }
            if self.on_overview() && self.style_button().contains(pt) {
                self.picker_open = !self.picker_open;
                self.card_editing = false;
                self.background_preview = None;
                if !self.animating {
                    self.redraw();
                }
                return;
            }
            if let Some(dir) = self.arrow_hit(pt) {
                let n = self.pages.len() as isize;
                let next = (self.current as isize + dir).rem_euclid(n) as usize;
                self.go_to(next);
                return;
            }
            if let Some(i) = self.dot_hit(pt) {
                self.go_to(i);
                return;
            }
        }
        let ev = match (down, double) {
            (true, true) => Mouse::DoubleClick(pt),
            (true, false) => Mouse::Down(pt),
            (false, _) => Mouse::Up(pt),
        };
        if self.page_mouse(ev) && !self.animating {
            self.redraw();
        }
    }

    fn on_drag_enter(&mut self) {
        self.dragging = true;
        if let Some(i) = self.pages.iter().position(|p| p.accepts_files()) {
            self.go_to(i);
        }
        self.set_expanded(true);
    }

    fn on_drag_leave(&mut self) {
        self.dragging = false;
        unsafe {
            SetTimer(self.hwnd, TIMER_COLLAPSE, 250, None);
        }
    }

    fn on_drop_data(&mut self, data: DropData) {
        self.dragging = false;
        match data {
            DropData::Files(paths) => self.on_drop(paths),
            DropData::Url { url, title } => {
                // Links become .url shortcuts in the local data folder, then go on the shelf.
                let dir = store::local_dir().join("Links");
                let _ = std::fs::create_dir_all(&dir);
                if let Ok(path) = droptarget::save_url_shortcut(&dir, &url, title.as_deref()) {
                    self.on_drop(vec![path]);
                }
            }
        }
    }

    fn on_drop(&mut self, paths: Vec<PathBuf>) {
        if let Some(i) = self.pages.iter().position(|p| p.accepts_files()) {
            self.go_to(i);
            self.pages[i].on_drop_files(&paths);
            self.set_expanded(true);
            self.redraw();
        }
    }

    fn on_tick(&mut self) {
        self.sync_tray();
        self.guard_z_order();
        if self.updates_enabled {
            self.update_countdown = self.update_countdown.saturating_sub(1);
            if self.update_countdown == 0 {
                update::check_now();
                self.update_countdown = 6 * 60 * 60;
            }
        }
        if let Some(clock) = &mut self.desktop_clock {
            clock.tick();
        }
        let st = unsafe { GetLocalTime() };
        let battery = if self.island_battery { read_battery() } else { Battery::default() };
        let mut redraw = (self.island_clock && st.wMinute != self.minute)
            || (self.island_battery && (battery.percent != self.battery.percent || battery.plugged != self.battery.plugged));
        self.minute = st.wMinute;
        self.battery = battery;
        for page in &mut self.pages {
            redraw |= page.tick();
        }
        self.refresh_activity();
        if redraw && !self.animating {
            self.redraw();
        }
        self.update_dashboard();
    }

    fn on_wake(&mut self) {
        let mut redraw = false;
        for page in &mut self.pages {
            redraw |= page.poll();
        }
        self.refresh_activity();
        if redraw && !self.animating {
            self.redraw();
        }
        self.update_dashboard();
    }

    fn end_keyboard(&mut self) {
        if !self.keyboard {
            return;
        }
        self.keyboard = false;
        self.pages[self.current].on_focus_lost();
        if !self.opened_by_click && !self.hovering && !self.pinned {
            self.set_expanded(false);
        }
        if !self.animating {
            self.redraw();
        }
    }

    fn on_char(&mut self, ch: char) {
        if self.keyboard && self.pages[self.current].on_char(ch) && !self.animating {
            self.redraw();
        }
    }

    fn on_key(&mut self, vk: u16) {
        if vk == VK_ESCAPE.0 {
            self.dismiss(true);
            return;
        }
        if !self.keyboard {
            return;
        }
        let redraw = self.pages[self.current].on_key(vk);
        if !self.pages[self.current].editing() {
            self.end_keyboard();
        } else if redraw && !self.animating {
            self.redraw();
        }
    }

    /// Collapsed, nothing else on screen, mascot enabled and battery not low.
    fn mascot_eligible(&self) -> bool {
        let battery_ok = self.battery.plugged || self.battery.percent.map_or(true, |p| p > 20);
        self.mascot_enabled
            && self.expand.target < 0.5
            && self.expand.value < 0.05
            && !self.keyboard
            && battery_ok
            && self.activity.is_none()
            && self.peek.is_none()
    }

    /// Advances the mascot to now; returns true while it needs animation frames.
    fn step_mascot(&mut self) -> bool {
        let now = Instant::now();
        let dt = (now - self.mascot_last).as_secs_f32();
        self.mascot_last = now;
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        let idle_ms = unsafe {
            if GetLastInputInfo(&mut info).as_bool() {
                GetTickCount().wrapping_sub(info.dwTime)
            } else {
                0
            }
        };
        let mut cursor = Point::default();
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_ok() && ScreenToClient(self.hwnd, &mut pt).as_bool() {
                let c = self.panel().center();
                cursor = Point { x: pt.x as f32 / self.scale - c.x, y: pt.y as f32 / self.scale - c.y };
            }
        }
        let eligible = self.mascot_eligible();
        self.mascot.update(dt, idle_ms, eligible, cursor)
    }

    /// Polls idle time twice a second while no animation is running, so the
    /// mascot can appear after 15 s of inactivity.
    fn on_mascot_timer(&mut self) {
        if self.appearance.reduce_motion || !self.island_visible || self.widgets_paused {
            return;
        }
        if !self.animating && self.step_mascot() {
            self.start_animation();
        }
    }

    fn show_tray_menu(&mut self) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open MARS"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("Open Settings"));
            if self.runtime.island_enabled {
                let label = if self.manual_hidden { w!("Show Island") } else { w!("Hide Island") };
                let _ = AppendMenuW(menu, MF_STRING, MENU_VISIBILITY, label);
            }
            let label = if self.runtime.island_enabled { w!("Disable Island") } else { w!("Enable Island") };
            let _ = AppendMenuW(menu, MF_STRING, MENU_ISLAND_ENABLED, label);
            let label = if self.widgets_paused { w!("Resume Widgets") } else { w!("Pause Widgets") };
            let _ = AppendMenuW(menu, MF_STRING, MENU_WIDGETS, label);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let available = if self.updates_enabled { update::available() } else { None };
            if let Some(update) = &available {
                let label = HSTRING::from(format!("Download MARS {}", update.version));
                let _ = AppendMenuW(menu, MF_STRING, MENU_UPDATE, &label);
                let _ = SetMenuDefaultItem(menu, MENU_UPDATE as u32, 0);
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            }
            let startup_flags = if startup_enabled() { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, startup_flags, MENU_STARTUP, w!("Start with Windows"));
            let mascot_flags = if self.mascot_enabled { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, mascot_flags, MENU_MASCOT, w!("MARS Mascot"));
            let minimal_flags = if self.minimal { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, minimal_flags, MENU_MINIMAL, w!("Minimal notch"));
            let monitors = monitors();
            if !monitors.is_empty() {
                if let Ok(submenu) = CreatePopupMenu() {
                    let selected = selected_monitor(&monitors, self.monitor.as_deref());
                    for (i, monitor) in monitors.iter().enumerate() {
                        let rect = monitor.rect;
                        let primary = if monitor.primary { " (primary)" } else { "" };
                        let label = HSTRING::from(format!(
                            "{}: {}x{}{primary}",
                            i + 1,
                            rect.right - rect.left,
                            rect.bottom - rect.top
                        ));
                        let flags = if selected.is_some_and(|m| m.handle == monitor.handle) {
                            MF_STRING | MF_CHECKED
                        } else {
                            MF_STRING
                        };
                        let _ = AppendMenuW(submenu, flags, MENU_MONITOR_FIRST + i, &label);
                    }
                    if AppendMenuW(menu, MF_POPUP, submenu.0 as usize, w!("Notch monitor")).is_err() {
                        let _ = DestroyMenu(submenu);
                    }
                }
            }
            if let Ok(submenu) = CreatePopupMenu() {
                for (i, style) in Background::ALL.into_iter().enumerate() {
                    let flags = if style == self.background && self.background_chosen { MF_STRING | MF_CHECKED } else { MF_STRING };
                    let _ = AppendMenuW(submenu, flags, MENU_BG_FIRST + i, &HSTRING::from(style.label()));
                }
                if AppendMenuW(menu, MF_POPUP, submenu.0 as usize, w!("Background")).is_err() {
                    let _ = DestroyMenu(submenu);
                }
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, w!("Exit"));
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, self.hwnd, None);
            let _ = DestroyMenu(menu);
            match cmd.0 as usize {
                MENU_OPEN => { let _ = PostMessageW(self.hwnd, WM_OPEN_DASHBOARD, WPARAM(0), LPARAM(0)); }
                MENU_SETTINGS => { let _ = PostMessageW(self.hwnd, WM_OPEN_DASHBOARD, WPARAM(1), LPARAM(0)); }
                MENU_VISIBILITY => self.toggle_island(),
                MENU_ISLAND_ENABLED => {
                    self.set_setting("island_enabled", if self.runtime.island_enabled { "0" } else { "1" });
                }
                MENU_WIDGETS => self.set_setting("pause_widgets", if self.widgets_paused { "0" } else { "1" }),
                MENU_UPDATE => {
                    if let Some(update) = available {
                        let _ = ShellExecuteW(None, w!("open"), &HSTRING::from(update.url), None, None, SW_SHOWNORMAL);
                    }
                }
                MENU_STARTUP => { set_startup(!startup_enabled()); self.update_dashboard(); }
                MENU_MASCOT => {
                    let value = if self.mascot_enabled { "0" } else { "1" };
                    self.set_setting("mascot", value);
                    self.on_mascot_timer();
                }
                MENU_MINIMAL => {
                    let value = if self.minimal { "0" } else { "1" };
                    self.set_setting("minimal", value);
                }
                MENU_EXIT => {
                    let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                id if (MENU_BG_FIRST..MENU_BG_FIRST + Background::ALL.len()).contains(&id) => {
                    self.set_setting(settings::BACKGROUND_KEY, Background::ALL[id - MENU_BG_FIRST].key());
                }
                id if id >= MENU_MONITOR_FIRST => {
                    if let Some(monitor) = monitors.get(id - MENU_MONITOR_FIRST) {
                        self.set_setting("monitor", &monitor.device);
                    }
                }
                _ => {}
            }
        }
    }
}

fn capsule_radius(height: f32, expansion: f32) -> f32 {
    let half_height = height / 2.0;
    ada_core::anim::lerp(half_height, half_height.min(22.0), expansion.clamp(0.0, 1.0))
}

/// Routes OLE drag-and-drop callbacks (UI thread) to the shell. They arrive
/// from the message loop, outside any App borrow, except when our own shelf
/// starts a drag; those nested calls are ignored.
struct ShellDrop;

fn with_app(f: impl FnOnce(&mut App)) {
    APP.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            if let Some(app) = slot.as_mut() {
                f(app);
            }
        }
    });
}

impl DropHandler for ShellDrop {
    fn drag_enter(&self) {
        with_app(App::on_drag_enter);
    }

    fn drag_leave(&self) {
        with_app(App::on_drag_leave);
    }

    fn drop(&self, data: DropData) {
        with_app(|app| app.on_drop_data(data));
    }
}

/// Peek layout: accent icon bubble on the left, title and body on the right.
fn draw_peek(ctx: &mut DrawCtx, panel: Rect, p: &Peek) {
    let c = Point { x: panel.x + 34.0, y: panel.h / 2.0 + 2.0 };
    ctx.fill_circle(c, 17.0, p.accent.with_alpha(0.22));
    let icon = Rect::new(c.x - 14.0, c.y - 14.0, 28.0, 28.0);
    if p.emoji {
        ctx.text(&p.icon, icon, TextStyle::emoji(17.0));
    } else {
        ctx.text(&p.icon, icon, TextStyle::icon(15.0, p.accent));
    }
    let x = panel.x + 62.0;
    let w = (panel.right() - 18.0 - x).max(0.0);
    let mid = panel.h / 2.0 + 2.0;
    ctx.text(&p.title, Rect::new(x, mid - 18.0, w, 18.0), TextStyle::new(13.5, Weight::Bold, theme::TEXT));
    ctx.text(&p.body, Rect::new(x, mid, w, 18.0), TextStyle::new(12.0, Weight::Regular, theme::TEXT_DIM));
}

/// One-time background picker shown on the Overview until a style is chosen:
/// a heading and one tile per style, each previewing its panel opacity over a
/// colorful backdrop (the live panel follows the hovered tile).
fn draw_picker(ctx: &mut DrawCtx, body: Rect, tiles: &[(Background, Rect)], shown: Background, dx: f32) {
    let heading = Rect::new(body.x, body.y, body.w, 18.0);
    ctx.text("Pick a look for your notch", heading, TextStyle::new(13.5, Weight::Bold, theme::TEXT).align(Align::Center));
    let sub = Rect::new(body.x, body.y + 17.0, body.w, 14.0);
    let hint = "Hover to preview, click to choose. You can change it later in Settings.";
    ctx.text(hint, sub, TextStyle::new(10.5, Weight::Regular, theme::TEXT_DIM).align(Align::Center));
    for &(style, r) in tiles {
        let r = r.offset(dx, 0.0);
        // Backdrop standing in for the wallpaper.
        ctx.fill_rect_gradient(
            r,
            12.0,
            Point { x: r.x, y: r.y },
            Point { x: r.right(), y: r.bottom() },
            &[(0.0, Color::rgba(0.93, 0.30, 0.62, 1.0)), (0.5, Color::rgba(0.55, 0.38, 1.0, 1.0)), (1.0, Color::rgba(0.10, 0.85, 0.65, 1.0))],
        );
        // The panel at this style's opacity.
        ctx.fill_rect(r.inset(8.0, 8.0), 8.0, theme::BG.with_alpha(style.opacity()));
        ctx.text(style.label(), r.inset(8.0, 8.0), TextStyle::new(12.5, Weight::Bold, theme::TEXT).align(Align::Center));
        let (color, width) = if style == shown { (theme::TEXT, 2.0) } else { (theme::BORDER, 1.0) };
        ctx.stroke_rect(r, 12.0, color, width, false);
    }
}

/// One page in the card editor.
struct Chip {
    page: usize,
    rect: Rect,
    title: String,
    accent: Color,
    /// Position among the shown cards (0 = first), `None` = not shown.
    position: Option<usize>,
}

/// Card editor: a hint line and one chip per page; shown cards are filled with
/// their accent and numbered, and offer a "move left" arrow on hover.
fn draw_editor(ctx: &mut DrawCtx, body: Rect, chips: &[Chip], hover: Option<(usize, bool)>, dx: f32) {
    let hint = format!("Pick up to {MAX_CARDS} cards. Click to add or remove, \u{2190} moves a card left.");
    let head = Rect::new(body.x, body.y, body.w, 16.0);
    ctx.text(&hint, head, TextStyle::new(11.0, Weight::Regular, theme::TEXT_DIM).align(Align::Center));
    for chip in chips {
        let r = chip.rect.offset(dx, 0.0);
        let hovered = hover.map(|(p, _)| p) == Some(chip.page);
        match chip.position {
            Some(_) => {
                ctx.fill_rect(r, CHIP_H / 2.0, chip.accent.with_alpha(if hovered { 0.95 } else { 0.78 }));
            }
            None => {
                ctx.fill_rect(r, CHIP_H / 2.0, if hovered { theme::CARD_HOVER } else { theme::CARD });
                ctx.stroke_rect(r, CHIP_H / 2.0, chip.accent.with_alpha(0.6), 1.0, false);
            }
        }
        let mut text_x = r.x + 10.0;
        if let Some(pos) = chip.position {
            let c = Point { x: r.x + 13.0, y: r.center().y };
            ctx.fill_circle(c, 8.0, Color::rgba(0.0, 0.0, 0.0, 0.35));
            let n = Rect::new(c.x - 8.0, c.y - 8.0, 16.0, 16.0);
            ctx.text(&(pos + 1).to_string(), n, TextStyle::new(10.5, Weight::Bold, theme::TEXT).align(Align::Center));
            text_x = r.x + 25.0;
        }
        let movable = chip.position.is_some_and(|p| p > 0) && hovered;
        let text_right = if movable { r.right() - CHIP_MOVE_W } else { r.right() - 8.0 };
        let label = Rect::new(text_x, r.y, (text_right - text_x).max(0.0), r.h);
        ctx.push_clip(label);
        ctx.text(&chip.title, label, TextStyle::new(11.5, Weight::Medium, theme::TEXT));
        ctx.pop_clip();
        if movable {
            let on_arrow = hover == Some((chip.page, true));
            let a = Rect::new(r.right() - CHIP_MOVE_W, r.y, CHIP_MOVE_W - 4.0, r.h);
            if on_arrow {
                ctx.fill_rect(a.inset(1.0, 4.0), 8.0, Color::rgba(0.0, 0.0, 0.0, 0.3));
            }
            ctx.text("\u{E72B}", a, TextStyle::icon(10.0, theme::TEXT));
        }
    }
}

/// Content area of an Overview card (what `Page::draw_card` receives).
fn card_content(card: Rect) -> Rect {
    card.inset(CARD_PAD_X, CARD_PAD_Y)
}

/// Overview card background: a translucent diagonal gradient of the page's
/// accent (no dark base, so the color stays bright), a soft top highlight and
/// a thin accent border.
fn draw_card_background(ctx: &mut DrawCtx, r: Rect, accent: Color, hovered: bool) {
    let boost = if hovered { 0.10 } else { 0.0 };
    ctx.fill_rect_gradient(
        r,
        theme::CARD_RADIUS,
        Point { x: r.x, y: r.y },
        Point { x: r.right(), y: r.bottom() },
        &[(0.0, accent.with_alpha(0.78 + boost)), (0.6, accent.with_alpha(0.52 + boost)), (1.0, accent.with_alpha(0.38 + boost))],
    );
    ctx.fill_rect_gradient(
        r,
        theme::CARD_RADIUS,
        Point { x: r.x, y: r.y },
        Point { x: r.x, y: r.y + r.h * 0.5 },
        &[(0.0, Color::rgba(1.0, 1.0, 1.0, 0.10)), (1.0, Color::rgba(1.0, 1.0, 1.0, 0.0))],
    );
    ctx.stroke_rect(r, theme::CARD_RADIUS, accent.with_alpha(if hovered { 0.75 } else { 0.40 }), 1.0, false);
}

fn draw_battery(ctx: &mut DrawCtx, center: Point, battery: &Battery) {
    let fraction = battery.percent.map_or(1.0, |p| p as f32 / 100.0);
    let color = match battery.percent {
        Some(p) if p <= 15 && !battery.plugged => theme::DANGER,
        Some(p) if p <= 30 && !battery.plugged => theme::WARN,
        _ => theme::ACCENT,
    };
    ctx.stroke_circle(center, 6.5, color.with_alpha(0.25), 2.0);
    ctx.arc(center, 6.5, fraction, color, 2.0);
    if battery.plugged {
        let r = Rect::new(center.x - 6.0, center.y - 6.0, 12.0, 12.0);
        ctx.text("\u{E945}", r, TextStyle::icon(7.5, color));
    }
}

fn startup_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None).is_ok() }
}

fn set_startup(enable: bool) -> bool {
    unsafe {
        if enable {
            let Ok(exe) = std::env::current_exe() else { return false };
            let value: Vec<u16> = format!("\"{}\" --startup", exe.display()).encode_utf16().chain(Some(0)).collect();
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                (value.len() * 2) as u32,
            ).is_ok()
        } else {
            !startup_enabled() || RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).is_ok()
        }
    }
}

/// The MARS tray icon at the system's small-icon size, built from embedded PNGs.
fn app_icon() -> (HICON, bool) {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON);
        let png: &[u8] = if size <= 16 {
            include_bytes!("../assets/icon/mars_16.png")
        } else {
            include_bytes!("../assets/icon/mars_32.png")
        };
        match CreateIconFromResourceEx(png, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR) {
            Ok(icon) => (icon, true),
            Err(_) => (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false),
        }
    }
}

fn add_tray_icon(hwnd: HWND) -> bool {
    unsafe {
        let (icon, owned) = app_icon();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        for (dst, src) in nid.szTip.iter_mut().zip(identity::NAME.encode_utf16()) {
            *dst = src;
        }
        let added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        if owned {
            let _ = DestroyIcon(icon);
        }
        added
    }
}

fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn dropped_paths(drop: HDROP) -> Vec<PathBuf> {
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(drop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(drop, i, Some(&mut buf));
            paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        DragFinish(drop);
        paths
    }
}

fn point_from_lparam(lparam: LPARAM, scale: f32) -> Point {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    Point { x: x / scale, y: y / scale }
}

fn primary_button_down() -> bool {
    unsafe {
        let button = if GetSystemMetrics(SM_SWAPBUTTON) == 0 { VK_LBUTTON } else { VK_RBUTTON };
        GetAsyncKeyState(i32::from(button.0)) < 0
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_OPEN_DASHBOARD {
        let _ = dashboard::show(hwnd, if wparam.0 == 1 { Panel::Island } else { Panel::Overview });
        with_app(App::update_dashboard);
        return LRESULT(0);
    }
    if msg == WM_SET_STARTUP {
        let saved = set_startup(wparam.0 != 0);
        dashboard::startup_result(startup_enabled(), saved);
        with_app(App::update_dashboard);
        return LRESULT(0);
    }
    if msg == WM_TOGGLE_ISLAND {
        with_app(App::toggle_island);
        return LRESULT(0);
    }
    if msg == WM_RESET_ISLAND_POSITION {
        with_app(App::reset_island_position);
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        dashboard::close();
        island_input::watch(None);
        unsafe {
            let _ = RevokeDragDrop(hwnd);
            remove_tray_icon(hwnd);
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }
    if matches!(msg, m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed)) {
        with_app(|app| { app.tray_registered = false; app.sync_tray(); });
        return LRESULT(0);
    }
    let handled = APP.with(|cell| {
        // Win32 re-enters the window procedure from calls like SetWindowRgn and
        // TrackPopupMenu; nested messages fall through to DefWindowProcW.
        let Ok(mut slot) = cell.try_borrow_mut() else {
            if matches!(msg, WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE) {
                PLACEMENT_PENDING.set(true);
            }
            return None;
        };
        let app = slot.as_mut()?;
        match msg {
            WM_MOUSEMOVE => app.on_mouse_move(point_from_lparam(lparam, app.scale)),
            WM_MOUSELEAVE => app.on_mouse_leave(),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let point = point_from_lparam(lparam, app.scale);
                if !app.begin_island_press(point) { app.on_button(point, true, msg == WM_LBUTTONDBLCLK); }
            }
            WM_LBUTTONUP => {
                if app.island_press.is_some() {
                    let released = unsafe { GetMessagePos() };
                    app.move_island_press_to(POINT {
                        x: released as i16 as i32,
                        y: (released >> 16) as i16 as i32,
                    });
                }
                if !app.end_island_press(true) {
                    app.on_button(point_from_lparam(lparam, app.scale), false, false);
                }
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                app.end_island_press(false);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / WHEEL_DELTA as f32;
                let mut pt = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut pt);
                }
                let pt = Point { x: pt.x as f32 / app.scale, y: pt.y as f32 / app.scale };
                if app.is_expanded() && app.page_mouse(Mouse::Wheel(pt, delta)) && !app.animating {
                    app.redraw();
                }
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(wparam.0 as u32) {
                    app.on_char(ch);
                }
            }
            WM_KEYDOWN => app.on_key(wparam.0 as u16),
            WM_ISLAND_DISMISS => app.dismiss(wparam.0 != 0),
            WM_KILLFOCUS => app.end_keyboard(),
            WM_DROPFILES => app.on_drop(dropped_paths(HDROP(wparam.0 as _))),
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => app.place_window(),
            WM_TIMER if wparam.0 == TIMER_ANIM => app.step_animation(),
            WM_TIMER if wparam.0 == TIMER_TICK => app.on_tick(),
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => app.on_collapse_timer(),
            WM_TIMER if wparam.0 == TIMER_MASCOT => app.on_mascot_timer(),
            WM_TIMER if wparam.0 == TIMER_PEEK => app.on_peek_timer(),
            WM_TIMER if wparam.0 == TIMER_ISLAND_PRESS => app.poll_island_press(),
            WM_HOTKEY => app.on_hotkey(wparam.0 as i32),
            WM_APP_CMD => app.on_commands(),
            WM_APP_WAKE => app.on_wake(),
            WM_APP_TRAY => {
                let event = (lparam.0 & 0xFFFF) as u32;
                if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                    app.show_tray_menu();
                } else if event == WM_LBUTTONUP {
                    if !app.island_visible {
                        unsafe { let _ = PostMessageW(hwnd, WM_OPEN_DASHBOARD, WPARAM(0), LPARAM(0)); }
                    } else if app.expand.target > 0.5 {
                        app.dismiss(false);
                    } else {
                        app.opened_by_click = true;
                        app.set_expanded(true);
                    }
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    if handled.is_some() && PLACEMENT_PENDING.replace(false) {
        with_app(App::place_window);
    }
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

/// Development aid: `MARS_OFFSET_X` shifts the notch horizontally.
fn dev_offset_x() -> i32 {
    std::env::var("MARS_OFFSET_X").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn window_size(scale: f32) -> (i32, i32) {
    ((theme::WINDOW_W * scale).round() as i32, (theme::WINDOW_H * scale).round() as i32)
}

pub fn run() -> Result<()> {
    unsafe {
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let instance = GetModuleHandleW(None)?;
        let class = identity::NOTCH_CLASS;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let scale = GetDpiForSystem() as f32 / 96.0;
        let (px_w, px_h) = window_size(scale);
        let screen_w = GetSystemMetrics(SM_CXSCREEN);

        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_ACCEPTFILES,
            class,
            identity::NAME_WIDE,
            WS_POPUP,
            (screen_w - px_w) / 2 + dev_offset_x(),
            0,
            px_w,
            px_h,
            None,
            None,
            instance,
            None,
        )?;

        let (gfx_hwnd, gfx) = create_gfx(hwnd, px_w, px_h, scale)?;
        let _ = ShowWindow(gfx_hwnd, SW_SHOWNOACTIVATE);
        let waker = Waker::new(hwnd);
        let mut app = App {
            hwnd,
            gfx_hwnd,
            gfx,
            scale,
            monitor: None,
            geometry: IslandGeometry::default(),
            floating: None,
            island_press: None,
            always_on_top: true,
            hide_in_fullscreen: true,
            expand: Spring::new(0.0, theme::SIZE_STIFFNESS, theme::SIZE_DAMPING),
            width: Spring::new(theme::COLLAPSED_W, theme::SIZE_STIFFNESS, theme::SIZE_DAMPING),
            height: Spring::new(theme::COLLAPSED_H, theme::SIZE_STIFFNESS, theme::SIZE_DAMPING),
            peek_t: Spring::new(0.0, 300.0, 30.0),
            page_shift: Spring::new(0.0, 420.0, 40.0),
            last_frame: Instant::now(),
            animating: false,
            anim_interval: 0,
            last_region: (0, 0, 0, 0),
            runtime: Runtime::default(),
            island_visible: false,
            manual_hidden: false,
            tray_registered: false,
            hovering: false,
            expand_on_hover: false,
            opened_by_click: false,
            keyboard: false,
            pages: Vec::new(),
            page_ids: Vec::new(),
            current: 0,
            battery: read_battery(),
            minute: GetLocalTime().wMinute,
            mascot: Mascot::new(),
            mascot_enabled: true,
            mascot_timer: false,
            mascot_last: Instant::now(),
            waker,
            minimal: false,
            updates_enabled: true,
            update_countdown: 10,
            disabled: Vec::new(),
            widget_order: Vec::new(),
            widgets_paused: false,
            island_clock: true,
            island_battery: true,
            suspended_widgets: Vec::new(),
            activity: None,
            peeks: VecDeque::new(),
            peek: None,
            peek_display: None,
            dragging: false,
            pinned: false,
            card_hover: None,
            background: Background::DEFAULT,
            appearance: Appearance::default(),
            background_chosen: true,
            background_preview: None,
            picker_open: false,
            overview_cards: None,
            card_editing: false,
            chip_hover: None,
            wheel_acc: 0.0,
            hotkeys: false,
            desktop_clock: None,
        };
        app.reload_settings();
        app.width.snap(app.width.target);
        app.height.snap(app.height.target);
        app.place_window();
        APP.with(|cell| *cell.borrow_mut() = Some(app));

        with_app(App::sync_tray);
        // OLE drop target: gives drag-over feedback (expand to the shelf) and
        // accepts links; WM_DROPFILES stays as a fallback if this fails.
        let _ = RegisterDragDrop(hwnd, &droptarget::create(Box::new(ShellDrop)));
        with_app(App::guard_z_order);
        SetTimer(hwnd, TIMER_TICK, 1000, None);
        if wants_dashboard(std::env::args_os(), Settings::load().runtime) {
            let _ = dashboard::show(hwnd, Panel::Overview);
            with_app(App::update_dashboard);
        }
        // Development aid: `MARS_TEST_PEEK=1` shows a sample peek at startup.
        if std::env::var_os("MARS_TEST_PEEK").is_some() {
            worker::peek(Peek {
                icon: "\u{1F44B}".to_string(),
                emoji: true,
                accent: theme::BLUE,
                title: "Merhaba!".to_string(),
                body: "This is a sample peek from MARS".to_string(),
                seconds: 4.0,
            });
        }

        let mut msg = MSG::default();
        let result = loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => break Err(windows::core::Error::from_win32()),
                0 => break Ok(()),
                _ => {
                    if !dashboard::handle_keys(&msg) {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        };
        // Release pages and graphics on the UI thread while OLE is still active.
        let app = APP.with(|cell| cell.borrow_mut().take());
        drop(app);
        result
    }
}

fn wants_dashboard(args: impl Iterator<Item = std::ffi::OsString>, runtime: Runtime) -> bool {
    !args.into_iter().any(|arg| {
        (arg == "--background" && runtime.background) || (arg == "--startup" && runtime.start_minimized && runtime.background)
    })
}

pub fn reopen_running() {
    for _ in 0..20 {
        unsafe {
            if let Ok(hwnd) = FindWindowW(identity::NOTCH_CLASS, identity::NAME_WIDE) {
                let mut process = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut process));
                if process != 0 { let _ = AllowSetForegroundWindow(process); }
                let _ = PostMessageW(hwnd, WM_OPEN_DASHBOARD, WPARAM(0), LPARAM(0));
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(75));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_placement_clamps_the_visible_panel_on_scaled_negative_monitor() {
        let work = RECT { left: -1920, top: -160, right: 0, bottom: 880 };
        let panel = Rect::new(180.0, 0.0, 420.0, 140.0);
        let left = floating_origin(POINT { x: -2400, y: -400 }, work, panel, 1.5);
        let right = floating_origin(POINT { x: -200, y: 1000 }, work, panel, 1.5);
        assert_eq!((left.x, left.y), (-2190, -160));
        assert_eq!((right.x, right.y), (-900, 670));
    }

    #[test]
    fn monitor_preference_falls_back_to_primary() {
        let monitor = |device: &str, primary| Monitor {
            handle: HMONITOR::default(),
            rect: RECT::default(),
            work: RECT::default(),
            device: device.to_string(),
            primary,
        };
        let monitors = [monitor("secondary", false), monitor("primary", true)];
        let selected = |device| selected_monitor(&monitors, device).map(|m| m.device.as_str());
        assert_eq!(selected(Some("secondary")), Some("secondary"));
        assert_eq!(selected(Some("disconnected")), Some("primary"));
        assert_eq!(selected(None), Some("primary"));
    }
}
