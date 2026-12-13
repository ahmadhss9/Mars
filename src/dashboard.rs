//! Native dashboard and keyboard navigation. The shell owns the application's lifetime.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use ada_core::{pages, store, worker::{self, ShellCmd}};
use windows::core::{w, HSTRING, PCWSTR, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{SetScrollInfo, DRAWITEMSTRUCT, ODS_FOCUS};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{diagnostics, settings};

const CLASS: PCWSTR = w!("MARSDashboard");
const RAIL: i32 = 192;
const X: i32 = RAIL + 34;
const NAV: u16 = 100;
const CONTROL: u16 = 300;
const STATUS: u16 = 298;
const WIDGET_LIST: u16 = 282;
const BG: COLORREF = COLORREF(0x00f7f6f4);
const INK: COLORREF = COLORREF(0x00251d1b);
const MUTED: COLORREF = COLORREF(0x00695e58);
const SIDE: COLORREF = COLORREF(0x00241818);
const SIDE_TEXT: COLORREF = COLORREF(0x00e6dcda);
const ACTIVE: COLORREF = COLORREF(0x00442d51);
const CARD: COLORREF = COLORREF(0x00ffffff);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Panel { Overview, Island, Media, Widgets, Appearance, Performance, Background, General, About }

impl Panel {
    const ALL: [(Self, &'static str); 9] = [
        (Self::Overview, "Dashboard"), (Self::Island, "Island settings"),
        (Self::Media, "Media settings"), (Self::Widgets, "Widgets"),
        (Self::Appearance, "Appearance"), (Self::Performance, "Performance"),
        (Self::Background, "Startup & background"), (Self::General, "General"),
        (Self::About, "About"),
    ];

    fn title(self) -> &'static str { Self::ALL[self as usize].1 }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub island: bool,
    pub media: String,
    pub widgets: usize,
    pub widgets_paused: bool,
    pub startup: bool,
}

#[derive(Clone, Copy)]
enum Action {
    Flag(&'static str), Feature(&'static str), Choice(pages::Choice),
    ApplyMedia, VisitProject, VisitNotices, ApplyStartup, Navigate(Panel), ToggleIsland, ResetIslandPosition, MoveWidget(isize),
    Backup, Restore, Reset, OpenSettingsFolder,
}

#[derive(Clone, Copy)]
enum Style { Normal, Heading, Nav, Quiet }

struct Control {
    hwnd: HWND,
    id: u16,
    rect: [i32; 4],
    style: Style,
    action: Option<Action>,
}

struct Window {
    hwnd: HWND,
    shell: HWND,
    panel: Panel,
    dpi: i32,
    fonts: [HFONT; 3],
    bg: HBRUSH,
    side: HBRUSH,
    active: HBRUSH,
    card: HBRUSH,
    icon: HICON,
    status: Status,
    nav: Vec<Control>,
    body: Vec<Control>,
    scroll: i32,
    monitor: diagnostics::Monitor,
    metrics_at: Option<Instant>,
    usage_enabled: bool,
}

thread_local! {
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
}

pub fn show(shell: HWND, panel: Panel) -> Result<()> {
    let existing = WINDOW.with(|slot| slot.borrow().as_ref().map(|window| window.hwnd));
    let hwnd = if let Some(hwnd) = existing {
        WINDOW.with(|slot| {
            if let Some(window) = slot.borrow_mut().as_mut() {
                if window.panel != panel { window.open_panel(panel); }
            }
        });
        hwnd
    } else {
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc), hInstance: module.into(), lpszClassName: CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default()
            };
            RegisterClassExW(&class);
            let dpi = GetDpiForSystem() as i32;
            let hwnd = CreateWindowExW(WS_EX_APPWINDOW | WS_EX_CONTROLPARENT, CLASS, w!("MARS Dashboard"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VSCROLL, CW_USEDEFAULT, CW_USEDEFAULT,
                898 * dpi / 96, 600 * dpi / 96, None, None, module, None)?;
            let mut window = Window::new(hwnd, shell);
            window.center();
            window.open_panel(panel);
            WINDOW.with(|slot| *slot.borrow_mut() = Some(window));
            hwnd
        }
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
        let focus = WINDOW.with(|slot| slot.borrow().as_ref().map(|window| window.nav[window.panel as usize].hwnd));
        if let Some(focus) = focus { let _ = SetFocus(focus); }
    }
    Ok(())
}

pub fn handle_keys(message: &MSG) -> bool {
    let hwnd = WINDOW.with(|slot| slot.borrow().as_ref().map(|window| window.hwnd));
    hwnd.is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() && IsDialogMessageW(hwnd, message).as_bool() })
}

pub fn visible() -> bool {
    WINDOW.with(|slot| slot.try_borrow().ok().and_then(|slot| slot.as_ref().map(|w| w.hwnd)))
        .is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
}

pub fn update(status: Status) {
    WINDOW.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            if let Some(window) = slot.as_mut() {
                if window.status != status {
                    window.status = status;
                    window.update_status();
                }
                window.update_metrics();
            }
        }
    });
}

pub fn close() {
    let hwnd = WINDOW.with(|slot| slot.borrow().as_ref().map(|window| window.hwnd));
    if let Some(hwnd) = hwnd {
        unsafe { let _ = DestroyWindow(hwnd); }
    }
}

pub fn startup_result(enabled: bool, saved: bool) {
    WINDOW.with(|slot| {
        if let Some(window) = slot.borrow_mut().as_mut() {
            window.status.startup = enabled;
            window.update_status();
            window.notice(if saved { "Startup setting saved." } else { "Windows could not change the startup setting." });
        }
    });
}

pub fn sync_preferences() {
    WINDOW.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else { return };
        let Some(window) = slot.as_mut() else { return };
        let values = store::read_kv(store::SETTINGS_FILE);
        let usage = flag_on(&values, "monitor_usage", true);
        if usage != window.usage_enabled {
            window.usage_enabled = usage;
            window.metrics_at = None;
            window.monitor = diagnostics::Monitor::default();
            window.update_metrics();
        }
        for item in &window.body {
            let checked = match item.action {
                Some(Action::Flag(key)) => settings::FLAGS.iter().find(|flag| flag.key == key)
                    .map(|flag| flag_on(&values, key, flag.default_on)),
                Some(Action::Feature(feature)) => Some(is_enabled(&values, feature)),
                Some(Action::Choice(choice)) => {
                    let current = values.get(choice.key).map(String::as_str).unwrap_or(choice.default);
                    if let Some(index) = choice.options.iter().position(|(value, _)| *value == current) {
                        unsafe { SendMessageW(item.hwnd, CB_SETCURSEL, WPARAM(index), LPARAM(0)); }
                    }
                    None
                }
                _ => None,
            };
            if let Some(value) = checked {
                unsafe { SendMessageW(item.hwnd, BM_SETCHECK, WPARAM(usize::from(value)), LPARAM(0)); }
            }
        }
    });
}

impl Window {
    fn new(hwnd: HWND, shell: HWND) -> Self {
        let dpi = unsafe { GetDpiForWindow(hwnd).max(96) as i32 };
        let mut window = unsafe {
            let png = include_bytes!("../assets/icon/mars_256.png");
            let icon = CreateIconFromResourceEx(png, true, 0x0003_0000, 40 * dpi / 96, 40 * dpi / 96, LR_DEFAULTCOLOR).unwrap_or_default();
            let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon.0 as isize));
            let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(icon.0 as isize));
            Self { hwnd, shell, panel: Panel::Overview, dpi, fonts: fonts(dpi), bg: CreateSolidBrush(BG),
                side: CreateSolidBrush(SIDE), active: CreateSolidBrush(ACTIVE), card: CreateSolidBrush(CARD), icon, status: Status::default(),
                nav: Vec::new(), body: Vec::new(), scroll: 0, monitor: diagnostics::Monitor::default(),
                metrics_at: None, usage_enabled: true }
        };
        for (index, (_, name)) in Panel::ALL.iter().enumerate() {
            let control = window.child(NAV + index as u16, w!("BUTTON"), name, WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                [12, 95 + index as i32 * 39, RAIL - 24, 35], Style::Nav, None);
            window.nav.push(control);
        }
        window
    }

    fn dip(&self, value: i32) -> i32 { value * self.dpi / 96 }

    fn center(&self) {
        unsafe {
            let mut monitor = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool() {
                let work = monitor.rcWork;
                let available_w = work.right - work.left;
                let available_h = work.bottom - work.top;
                let width = self.dip(898).min(available_w);
                let height = self.dip(600).min(available_h);
                let _ = SetWindowPos(self.hwnd, None, work.left + (available_w - width) / 2,
                    work.top + (available_h - height) / 2, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn child(&self, id: u16, class: PCWSTR, label: &str, style: WINDOW_STYLE,
        rect: [i32; 4], visual: Style, action: Option<Action>) -> Control {
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(label), WS_CHILD | WS_VISIBLE | style,
                0, 0, 0, 0, self.hwnd, HMENU(id as usize as _), instance, None).unwrap_or_default()
        };
        Control { hwnd, id, rect, style: visual, action }
    }

    fn open_panel(&mut self, panel: Panel) {
        for control in self.body.drain(..) { unsafe { let _ = DestroyWindow(control.hwnd); } }
        self.panel = panel;
        self.scroll = 0;
        self.metrics_at = None;
        self.monitor = diagnostics::Monitor::default();
        self.label(panel.title(), [X, 33, 560, 48], Style::Heading);
        let values = store::read_kv(store::SETTINGS_FILE);
        let mut y = 104;
        match panel {
            Panel::Overview => {
                for (index, title) in ["Island", "Now playing", "Widgets", "Startup"].into_iter().enumerate() {
                    let x = X + (index % 2) as i32 * 225 + 15;
                    let top = y + (index / 2) as i32 * 106 + 12;
                    self.label(title, [x, top, 181, 24], Style::Normal);
                    self.label("", [x, top + 31, 181, 32], Style::Quiet);
                }
                y += 229;
                self.button("Show / hide island", Action::ToggleIsland, &mut y);
                self.button("Island settings", Action::Navigate(Panel::Island), &mut y);
                self.button("Media settings", Action::Navigate(Panel::Media), &mut y);
            }
            Panel::Island => {
                for key in ["island_position", "island_margin", "island_width", "island_height"] { self.pick(key, &values, &mut y); }
                for key in ["expand_on_hover", "always_on_top", "hide_in_fullscreen", "minimal", "nocapture"] { self.flag(key, &values, &mut y); }
                self.flag("island_enabled", &values, &mut y);
                self.button("Return to startup position", Action::ResetIslandPosition, &mut y);
            }
            Panel::Media => {
                self.check("Enable media integration", Action::Feature("media"), is_enabled(&values, "media"), &mut y);
                self.edit("Preferred app", "media_preferred_app", &values, 280, &mut y);
                self.edit("Excluded apps", "media_excluded_apps", &values, 281, &mut y);
                self.label("Use app names or Windows app IDs. Separate excluded apps with commas.", [X, y, 555, 36], Style::Quiet);
                y += 48;
                self.button("Apply media settings", Action::ApplyMedia, &mut y);
            }
            Panel::Widgets => {
                for key in ["pause_widgets", "island_clock", "island_battery", "desktopclock"] { self.flag(key, &values, &mut y); }
                self.label("Island page order", [X, y + 5, 300, 26], Style::Heading);
                y += 45;
                let order = settings::ordered_widgets(&values);
                let features = pages::features(&order);
                let list = self.child(WIDGET_LIST, w!("LISTBOX"), "", WS_TABSTOP | WS_BORDER | WS_VSCROLL,
                    [X, y, 287, 125], Style::Normal, None);
                for feature in &features {
                    let name = HSTRING::from(feature.label);
                    unsafe { SendMessageW(list.hwnd, LB_ADDSTRING, WPARAM(0), LPARAM(name.as_ptr() as isize)); }
                }
                unsafe { SendMessageW(list.hwnd, LB_SETCURSEL, WPARAM(0), LPARAM(0)); }
                self.body.push(list);
                for (offset, label, action) in [(0, "Move up", -1), (45, "Move down", 1)] {
                    self.body.push(self.child(CONTROL + self.body.len() as u16, w!("BUTTON"), label, WS_TABSTOP,
                        [X + 308, y + offset, 118, 34], Style::Normal, Some(Action::MoveWidget(action))));
                }
                y += 149;
                self.label("Enabled widget pages", [X, y, 310, 30], Style::Heading);
                y += 45;
                for feature in &features {
                    self.check(feature.label, Action::Feature(feature.id), is_enabled(&values, feature.id), &mut y);
                }
            }
            Panel::Appearance => {
                for key in ["background", "island_accent", "glass_opacity"] { self.pick(key, &values, &mut y); }
                for key in ["glass_effects", "accent_glow", "mascot"] { self.flag(key, &values, &mut y); }
            }
            Panel::Performance => {
                self.flag("reduce_motion", &values, &mut y);
                self.flag("low_resource", &values, &mut y);
                self.flag("monitor_usage", &values, &mut y);
                self.usage_enabled = flag_on(&values, "monitor_usage", true);
                y += 15;
                for (index, label) in ["Working set", "Peak working set", "CPU (one logical core)"].into_iter().enumerate() {
                    self.label(label, [X, y, 185, 28], Style::Normal);
                    self.body.push(self.child(283 + index as u16, w!("STATIC"), "", WINDOW_STYLE(0),
                        [X + 197, y, 210, 28], Style::Quiet, None));
                    y += 35;
                }
            }
            Panel::Background => {
                self.check("Start with Windows", Action::ApplyStartup, self.status.startup, &mut y);
                for key in ["start_minimized", "show_island_on_launch", "run_background", "close_to_tray", "show_tray"] { self.flag(key, &values, &mut y); }
            }
            Panel::General => {
                self.flag("updates", &values, &mut y);
                self.flag("logging", &values, &mut y);
                y += 12;
                self.button("Back up settings", Action::Backup, &mut y);
                self.button("Restore settings backup", Action::Restore, &mut y);
                self.button("Reset preferences", Action::Reset, &mut y);
                self.button("Open settings folder", Action::OpenSettingsFolder, &mut y);
            }
            Panel::About => {
                self.label(concat!("Version ", env!("CARGO_PKG_VERSION")), [X, y, 290, 26], Style::Normal);
                y += 38;
                self.label("Apache License 2.0", [X, y, 290, 26], Style::Quiet);
                y += 44;
                self.button("View project on GitHub", Action::VisitProject, &mut y);
                self.button("Third-party notices", Action::VisitNotices, &mut y);
            }
        }
        self.body.push(self.child(STATUS, w!("STATIC"), "", WINDOW_STYLE(0), [X, y + 12, 580, 35], Style::Quiet, None));
        self.update_status();
        self.update_metrics();
        self.layout();
        unsafe { let _ = InvalidateRect(self.hwnd, None, true); }
        for control in &self.nav { unsafe { let _ = InvalidateRect(control.hwnd, None, true); } }
    }

    fn label(&mut self, text: &str, rect: [i32; 4], style: Style) {
        self.body.push(self.child(CONTROL + self.body.len() as u16, w!("STATIC"), text, WINDOW_STYLE(0), rect, style, None));
    }

    fn check(&mut self, label: &str, action: Action, checked: bool, y: &mut i32) {
        let item = self.child(CONTROL + self.body.len() as u16, w!("BUTTON"), label,
            WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32), [X, *y, 420, 31], Style::Normal, Some(action));
        unsafe { SendMessageW(item.hwnd, BM_SETCHECK, WPARAM(usize::from(checked)), LPARAM(0)); }
        self.body.push(item);
        *y += 35;
    }

    fn flag(&mut self, key: &str, values: &BTreeMap<String, String>, y: &mut i32) {
        if let Some(flag) = settings::FLAGS.iter().find(|flag| flag.key == key) {
            self.check(flag.label, Action::Flag(flag.key), flag_on(values, flag.key, flag.default_on), y);
        }
    }

    fn pick(&mut self, key: &str, values: &BTreeMap<String, String>, y: &mut i32) {
        let Some(&choice) = settings::CHOICES.iter().find(|choice| choice.key == key) else { return };
        self.label(choice.label, [X, *y + 3, 160, 28], Style::Normal);
        let item = self.child(CONTROL + self.body.len() as u16, w!("COMBOBOX"), "", WS_TABSTOP | WS_VSCROLL
            | WINDOW_STYLE(CBS_DROPDOWNLIST as u32), [X + 177, *y, 225, 225], Style::Normal, Some(Action::Choice(choice)));
        let current = values.get(key).map(String::as_str).unwrap_or(choice.default);
        let mut selected = choice.options.iter().position(|(value, _)| *value == choice.default).unwrap_or(0);
        for (index, (value, label)) in choice.options.iter().enumerate() {
            let label = HSTRING::from(*label);
            unsafe { SendMessageW(item.hwnd, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize)); }
            if *value == current { selected = index; }
        }
        unsafe { SendMessageW(item.hwnd, CB_SETCURSEL, WPARAM(selected), LPARAM(0)); }
        self.body.push(item);
        *y += 45;
    }

    fn edit(&mut self, label: &str, key: &str, values: &BTreeMap<String, String>, id: u16, y: &mut i32) {
        self.label(label, [X, *y + 3, 160, 27], Style::Normal);
        self.body.push(self.child(id, w!("EDIT"), values.get(key).map(String::as_str).unwrap_or_default(),
            WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32), [X + 177, *y, 315, 27], Style::Normal, None));
        *y += 42;
    }

    fn button(&mut self, label: &str, action: Action, y: &mut i32) {
        self.body.push(self.child(CONTROL + self.body.len() as u16, w!("BUTTON"), label, WS_TABSTOP,
            [X, *y, 230, 34], Style::Normal, Some(action)));
        *y += 44;
    }

    fn command(&mut self, id: u16, code: u16) {
        if let Some((panel, _)) = id.checked_sub(NAV).and_then(|index| Panel::ALL.get(index as usize)) {
            self.open_panel(*panel);
            return;
        }
        let Some(control) = self.body.iter().find(|item| item.id == id) else { return };
        let Some(action) = control.action else { return };
        let hwnd = control.hwnd;
        let outcome = match action {
            Action::Flag(key) => settings::set(key, if checked(hwnd) { "1" } else { "0" }),
            Action::Feature(feature) => set_feature(feature, checked(hwnd)),
            Action::Choice(choice) if code == CBN_SELCHANGE as u16 => {
                let index = unsafe { SendMessageW(hwnd, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                let Some((key, _)) = choice.options.get(index as usize) else { return };
                settings::set(choice.key, key)
            }
            Action::ApplyMedia => {
                let edit = |id| self.body.iter().find(|control| control.id == id).map(|c| text(c.hwnd)).unwrap_or_default();
                store::update_kv(store::SETTINGS_FILE, |values| {
                    values.insert("media_preferred_app".into(), edit(280).trim().into());
                    values.insert("media_excluded_apps".into(), edit(281).trim().into());
                })
            }
            Action::ApplyStartup => {
                unsafe { let _ = PostMessageW(self.shell, crate::shell::WM_SET_STARTUP, WPARAM(usize::from(checked(hwnd))), LPARAM(0)); }
                return;
            }
            Action::VisitProject => {
                unsafe { let _ = windows::Win32::UI::Shell::ShellExecuteW(self.hwnd, w!("open"), w!("https://github.com/ahmadhss9/Mars"), None, None, SW_SHOWNORMAL); }
                return;
            }
            Action::VisitNotices => {
                unsafe { let _ = windows::Win32::UI::Shell::ShellExecuteW(self.hwnd, w!("open"), w!("https://github.com/ahmadhss9/Mars/blob/main/NOTICE"), None, None, SW_SHOWNORMAL); }
                return;
            }
            Action::OpenSettingsFolder => {
                let path = HSTRING::from(store::data_dir().as_os_str());
                unsafe { let _ = windows::Win32::UI::Shell::ShellExecuteW(self.hwnd, w!("open"), &path, None, None, SW_SHOWNORMAL); }
                return;
            }
            Action::Backup => {
                match settings::backup() {
                    Ok(()) => self.notice("Saved settings-backup.ini in the settings folder."),
                    Err(error) => self.notice(&format!("Could not back up settings. {error}")),
                }
                return;
            }
            Action::Restore | Action::Reset => {
                let restoring = matches!(action, Action::Restore);
                let prompt = if restoring { w!("Replace your current preferences with the saved backup?") }
                    else { w!("Reset MARS preferences to their defaults?") };
                if unsafe { MessageBoxW(self.hwnd, prompt, w!("MARS preferences"), MB_YESNO | MB_DEFBUTTON2) } != IDYES { return; }
                if restoring { settings::restore() } else { settings::reset() }
            }
            Action::Navigate(panel) => { self.open_panel(panel); return; }
            Action::ToggleIsland => {
                unsafe { let _ = PostMessageW(self.shell, crate::shell::WM_TOGGLE_ISLAND, WPARAM(0), LPARAM(0)); }
                return;
            }
            Action::ResetIslandPosition => {
                unsafe { let _ = PostMessageW(self.shell, crate::shell::WM_RESET_ISLAND_POSITION, WPARAM(0), LPARAM(0)); }
                return;
            }
            Action::MoveWidget(delta) => {
                let Some(item) = self.body.iter().find(|item| item.id == WIDGET_LIST) else { return };
                let index = unsafe { SendMessageW(item.hwnd, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                let mut order = settings::ordered_widgets(&store::read_kv(store::SETTINGS_FILE));
                let next = index + delta;
                if index < 0 || next < 0 || next as usize >= order.len() { return; }
                order.swap(index as usize, next as usize);
                let saved = settings::set(settings::WIDGET_ORDER, &order.join(","));
                if saved.is_ok() {
                    let scroll = self.scroll;
                    self.open_panel(Panel::Widgets);
                    self.scroll = scroll;
                    self.layout();
                    if let Some(item) = self.body.iter().find(|item| item.id == WIDGET_LIST) {
                        unsafe { SendMessageW(item.hwnd, LB_SETCURSEL, WPARAM(next as usize), LPARAM(0)); }
                    }
                }
                saved
            }
            _ => return,
        };
        match outcome {
            Ok(()) => {
                worker::send(ShellCmd::ReloadSettings);
                self.notice("Settings applied.");
            }
            Err(error) => {
                diagnostics::log("A dashboard settings operation failed");
                self.notice(&format!("Settings could not be saved. {error}"));
            }
        }
    }

    fn notice(&self, message: &str) {
        if let Some(label) = self.body.iter().find(|item| item.id == STATUS) { set_text(label.hwnd, message); }
    }

    fn update_status(&self) {
        match self.panel {
            Panel::Overview => {
                let labels = [if self.status.island { "Visible" } else { "Hidden" }.into(),
                    if self.status.media.is_empty() { "Nothing playing".into() } else { self.status.media.clone() },
                    if self.status.widgets_paused { "Paused".into() } else { format!("{} enabled", self.status.widgets) },
                    if self.status.startup { "Starts with Windows" } else { "Manual launch" }.into()];
                for (index, label) in labels.iter().enumerate() {
                    if let Some(control) = self.body.get(2 + index * 2) { set_text(control.hwnd, label); }
                }
            }
            Panel::Background => {
                if let Some(control) = self.body.iter().find(|item| matches!(item.action, Some(Action::ApplyStartup))) {
                    unsafe { SendMessageW(control.hwnd, BM_SETCHECK, WPARAM(usize::from(self.status.startup)), LPARAM(0)); }
                }
            }
            _ => {}
        }
    }

    fn update_metrics(&mut self) {
        if self.panel != Panel::Performance || self.metrics_at.is_some_and(|when| when.elapsed() < Duration::from_secs(1)) { return; }
        let sample = self.usage_enabled.then(|| self.monitor.sample());
        let format = |number: Option<f64>, unit| number.map_or_else(|| "—".into(), |number| format!("{number:.2}{unit}"));
        let values = sample.map(|sample| [format(sample.working_mib, " MiB"), format(sample.peak_mib, " MiB"), format(sample.cpu_percent, "%")]);
        for index in 0..3 {
            if let Some(item) = self.body.iter().find(|item| item.id == 283 + index as u16) {
                set_text(item.hwnd, values.as_ref().map_or("Off", |values| &values[index]));
            }
        }
        self.metrics_at = Some(Instant::now());
    }

    fn layout(&mut self) {
        let mut bounds = RECT::default();
        unsafe { let _ = GetClientRect(self.hwnd, &mut bounds); }
        let height = bounds.bottom * 96 / self.dpi;
        let content = self.body.last().map_or(0, |item| item.rect[1] + item.rect[3] + 25);
        self.scroll = self.scroll.clamp(0, (content - height).max(0));
        let info = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0, nMax: content, nPage: height.max(1) as u32, nPos: self.scroll, ..Default::default() };
        unsafe { SetScrollInfo(self.hwnd, SB_VERT, &info, true); }
        let width = bounds.right * 96 / self.dpi;
        for (is_body, item) in self.nav.iter().map(|item| (false, item)).chain(self.body.iter().map(|item| (true, item))) {
            let [x, mut y, w, mut h] = item.rect;
            if !is_body {
                let gap = ((height - 91) / Panel::ALL.len() as i32).clamp(24, 39);
                y = 91 + (item.id - NAV) as i32 * gap;
                h = h.min(gap - 2);
            }
            let scroll = if is_body { self.scroll } else { 0 };
            let font = self.fonts[match item.style { Style::Heading => 1, Style::Quiet => 2, _ => 0 }];
            unsafe {
                SendMessageW(item.hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
                let _ = MoveWindow(item.hwnd, self.dip(x), self.dip(y - scroll), self.dip(w.min((width - x - 24).max(1))), self.dip(h), true);
            }
        }
        unsafe { let _ = InvalidateRect(self.hwnd, None, true); }
    }

    fn paint(&self) {
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(self.hwnd, &mut paint);
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            FillRect(dc, &client, self.bg);
            let rail = RECT { right: self.dip(RAIL), ..client };
            FillRect(dc, &rail, self.side);
            self.paint_cards(dc);
            if !self.icon.is_invalid() {
                let _ = DrawIconEx(dc, self.dip(20), self.dip(23), self.icon, self.dip(42), self.dip(42), 0, None, DI_NORMAL);
            }
            let mut text = "MARS".encode_utf16().collect::<Vec<_>>();
            let original = SelectObject(dc, self.fonts[1]);
            SetTextColor(dc, SIDE_TEXT);
            SetBkMode(dc, TRANSPARENT);
            let mut brand = RECT { left: self.dip(72), top: self.dip(21), right: self.dip(179), bottom: self.dip(65) };
            DrawTextW(dc, &mut text, &mut brand, DT_SINGLELINE | DT_VCENTER);
            SelectObject(dc, original);
            let _ = EndPaint(self.hwnd, &paint);
        }
    }

    fn paint_cards(&self, dc: HDC) {
        if self.panel != Panel::Overview { return; }
        unsafe {
            let old = SelectObject(dc, self.card);
            let pen = SelectObject(dc, GetStockObject(NULL_PEN));
            for index in 0..4 {
                let (left, top) = (X + index % 2 * 225, 104 + index / 2 * 106 - self.scroll);
                let _ = RoundRect(dc, self.dip(left), self.dip(top), self.dip(left + 212), self.dip(top + 93), self.dip(18), self.dip(18));
            }
            SelectObject(dc, pen);
            SelectObject(dc, old);
        }
    }

    fn paint_nav(&self, item: &DRAWITEMSTRUCT) {
        let index = item.CtlID.saturating_sub(u32::from(NAV)) as usize;
        let Some((panel, name)) = Panel::ALL.get(index) else { return };
        let mut label = name.encode_utf16().collect::<Vec<_>>();
        let mut rect = item.rcItem;
        unsafe {
            FillRect(item.hDC, &rect, self.side);
            if *panel == self.panel {
                let previous = SelectObject(item.hDC, self.active);
                let pen = SelectObject(item.hDC, GetStockObject(NULL_PEN));
                let _ = RoundRect(item.hDC, rect.left, rect.top, rect.right, rect.bottom, self.dip(12), self.dip(12));
                SelectObject(item.hDC, pen);
                SelectObject(item.hDC, previous);
            }
            SetTextColor(item.hDC, SIDE_TEXT);
            SetBkMode(item.hDC, TRANSPARENT);
            let old_font = SelectObject(item.hDC, self.fonts[0]);
            rect.left += self.dip(12);
            DrawTextW(item.hDC, &mut label, &mut rect, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
            SelectObject(item.hDC, old_font);
            if item.itemState.0 & ODS_FOCUS.0 != 0 { let _ = DrawFocusRect(item.hDC, &item.rcItem); }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            for font in self.fonts { let _ = DeleteObject(font); }
            for brush in [self.bg, self.side, self.active, self.card] { let _ = DeleteObject(brush); }
            if !self.icon.is_invalid() { let _ = DestroyIcon(self.icon); }
        }
    }
}

fn fonts(dpi: i32) -> [HFONT; 3] {
    [(15, 400), (29, 600), (14, 400)].map(|(size, weight)| unsafe {
        CreateFontW(-size * dpi / 96, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET.0.into(),
            OUT_DEFAULT_PRECIS.0.into(), CLIP_DEFAULT_PRECIS.0.into(), CLEARTYPE_QUALITY.0.into(),
            u32::from(DEFAULT_PITCH.0), w!("Segoe UI"))
    })
}

fn checked(hwnd: HWND) -> bool { unsafe { SendMessageW(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1 } }

fn set_text(hwnd: HWND, text: &str) { unsafe { let _ = SetWindowTextW(hwnd, &HSTRING::from(text)); } }

fn text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut buffer = vec![0; len + 1];
    let len = unsafe { GetWindowTextW(hwnd, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..len])
}

fn flag_on(settings: &BTreeMap<String, String>, key: &str, default: bool) -> bool {
    match settings.get(key).map(String::as_str) { Some("1") => true, Some("0") => false, _ => default }
}

fn is_enabled(values: &BTreeMap<String, String>, feature: &str) -> bool {
    !settings::disabled_features(values).iter().any(|id| id == feature)
}

fn set_feature(feature: &str, enabled: bool) -> io::Result<()> {
    store::update_kv(store::SETTINGS_FILE, |settings| {
        let mut disabled = settings::disabled_features(settings);
        disabled.retain(|id| id != feature);
        if !enabled { disabled.push(feature.into()); }
        settings.insert("widget_privacy_configured".into(), "1".into());
        settings.insert(pages::DISABLED_KEY.into(), disabled.join(","));
    })
}

extern "system" fn wndproc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_CLOSE {
        let runtime = settings::Settings::load().runtime;
        let shell = WINDOW.with(|slot| slot.borrow().as_ref().map(|window| window.shell));
        unsafe {
            if !runtime.background {
                if let Some(shell) = shell { let _ = PostMessageW(shell, WM_CLOSE, WPARAM(0), LPARAM(0)); }
            } else if runtime.close_to_tray {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                let _ = DestroyWindow(hwnd);
            }
        }
        return LRESULT(0);
    }
    if message == WM_NCDESTROY {
        WINDOW.with(|slot| { if let Ok(mut slot) = slot.try_borrow_mut() { *slot = None; } });
    }
    let result = WINDOW.with(|slot| {
        let mut slot = slot.try_borrow_mut().ok()?;
        let window = slot.as_mut()?;
        unsafe {
            match message {
                WM_PAINT => window.paint(),
                WM_ERASEBKGND => return Some(LRESULT(1)),
                WM_DRAWITEM => { window.paint_nav(&*(lp.0 as *const DRAWITEMSTRUCT)); return Some(LRESULT(1)); }
                WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                    let dc = HDC(wp.0 as _);
                    let item = window.body.iter().find(|item| item.hwnd.0 as isize == lp.0);
                    let quiet = item.is_some_and(|item| matches!(item.style, Style::Quiet));
                    let card = window.panel == Panel::Overview && item.is_some_and(|item| (CONTROL + 1..=CONTROL + 8).contains(&item.id));
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, if quiet { MUTED } else { INK });
                    return Some(LRESULT(if card { window.card } else { window.bg }.0 as isize));
                }
                WM_COMMAND => window.command(wp.0 as u16, (wp.0 >> 16) as u16),
                WM_SIZE => window.layout(),
                WM_GETMINMAXINFO => {
                    let limits = &mut *(lp.0 as *mut MINMAXINFO);
                    limits.ptMinTrackSize.x = window.dip(675);
                    limits.ptMinTrackSize.y = window.dip(470);
                }
                WM_VSCROLL => {
                    window.scroll = match SCROLLBAR_COMMAND(wp.0 as u16 as i32) {
                        SB_LINEUP => window.scroll - 32, SB_LINEDOWN => window.scroll + 32,
                        SB_PAGEUP => window.scroll - 290, SB_PAGEDOWN => window.scroll + 290,
                        SB_THUMBPOSITION | SB_THUMBTRACK => (wp.0 >> 16) as i32,
                        _ => window.scroll,
                    };
                    window.layout();
                }
                WM_MOUSEWHEEL => { window.scroll -= ((wp.0 >> 16) as i16 as i32 / 120) * 40; window.layout(); }
                WM_DPICHANGED => {
                    let rect = &*(lp.0 as *const RECT);
                    let dpi = (wp.0 as u16).max(96) as i32;
                    let old = std::mem::replace(&mut window.fonts, fonts(dpi));
                    window.dpi = dpi;
                    let _ = SetWindowPos(hwnd, None, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE);
                    window.layout();
                    for font in old { let _ = DeleteObject(font); }
                }
                _ => return None,
            }
        }
        Some(LRESULT(0))
    });
    result.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, wp, lp) })
}
