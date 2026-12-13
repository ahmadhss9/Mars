//! Optional borderless desktop clock window shown in the bottom-right corner
//! of the primary monitor whenever the desktop (or the notch itself) is in front.

use windows::core::{w, Error, PCWSTR, Result};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetForegroundWindow,
    RegisterClassExW, SetWindowPos, ShowWindow, SystemParametersInfoW, HTTRANSPARENT, HWND_BOTTOM,
    MA_NOACTIVATE, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_ERASEBKGND,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

use ada_core::gfx::{Align, Color, Gfx, Rect, TextStyle, Weight};

const CLASS_NAME: PCWSTR = w!("MARSDesktopClock");
const WINDOW_W: f32 = 340.0;
const WINDOW_H: f32 = 128.0;
const MARGIN: f32 = 48.0;

const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MinuteKey {
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
}

impl From<&SYSTEMTIME> for MinuteKey {
    fn from(st: &SYSTEMTIME) -> Self {
        Self {
            year: st.wYear,
            month: st.wMonth,
            day: st.wDay,
            hour: st.wHour,
            minute: st.wMinute,
        }
    }
}

pub struct DesktopClock {
    hwnd: HWND,
    gfx: Gfx,
    last_minute: Option<MinuteKey>,
    visible: bool,
}

impl DesktopClock {
    pub fn new() -> Result<Self> {
        let scale = unsafe { GetDpiForSystem() }.max(1) as f32 / 96.0;
        let px_w = (WINDOW_W * scale).round().max(1.0) as i32;
        let px_h = (WINDOW_H * scale).round().max(1.0) as i32;
        let margin_px = (MARGIN * scale).round() as i32;
        let work = work_area()?;
        let x = (work.right - margin_px - px_w).max(work.left);
        let y = (work.bottom - margin_px - px_h).max(work.top);

        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_win32());
            }
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("MARS Desktop Clock"),
                WS_POPUP,
                x,
                y,
                px_w,
                px_h,
                None,
                None,
                instance,
                None,
            )?
        };

        let gfx = match Gfx::new(hwnd, px_w as u32, px_h as u32, scale) {
            Ok(gfx) => gfx,
            Err(err) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(err);
            }
        };

        let mut clock = Self { hwnd, gfx, last_minute: None, visible: false };
        clock.tick();
        Ok(clock)
    }

    pub fn tick(&mut self) {
        let want_visible = should_show();
        let vis_changed = want_visible != self.visible;
        if want_visible {
            let st = unsafe { GetLocalTime() };
            let key = MinuteKey::from(&st);
            if vis_changed || self.last_minute != Some(key) {
                self.last_minute = Some(key);
                self.redraw(&st);
            }
        }
        if vis_changed {
            self.visible = want_visible;
            unsafe {
                let _ = ShowWindow(
                    self.hwnd,
                    if want_visible { SW_SHOWNOACTIVATE } else { SW_HIDE },
                );
                if want_visible {
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND_BOTTOM,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                    );
                }
            }
        }
    }

    fn redraw(&self, st: &SYSTEMTIME) {
        let time = format_time(st);
        let date = format_date(st);
        let time_rect = Rect::new(0.0, 4.0, WINDOW_W - 6.0, 84.0);
        let date_rect = Rect::new(0.0, 88.0, WINDOW_W - 6.0, 28.0);
        let white = Color::rgba(1.0, 1.0, 1.0, 1.0);
        let date_color = Color::rgba(1.0, 1.0, 1.0, 0.70);
        let shadow_soft = Color::rgba(0.0, 0.0, 0.0, 0.20);
        let shadow_crisp = Color::rgba(0.0, 0.0, 0.0, 0.36);
        let date_shadow = Color::rgba(0.0, 0.0, 0.0, 0.30);

        let _ = self.gfx.frame(|ctx| {
            ctx.text(&time, time_rect.offset(0.0, 3.0), TextStyle::new(72.0, Weight::Bold, shadow_soft).align(Align::Right));
            ctx.text(&time, time_rect.offset(0.0, 1.5), TextStyle::new(72.0, Weight::Bold, shadow_crisp).align(Align::Right));
            ctx.text(&time, time_rect, TextStyle::new(72.0, Weight::Bold, white).align(Align::Right));

            ctx.text(&date, date_rect.offset(0.0, 1.5), TextStyle::new(18.0, Weight::Regular, date_shadow).align(Align::Right));
            ctx.text(&date, date_rect, TextStyle::new(18.0, Weight::Regular, date_color).align(Align::Right));
        });
    }
}

impl Drop for DesktopClock {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn format_time(st: &SYSTEMTIME) -> String {
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

fn format_date(st: &SYSTEMTIME) -> String {
    format!(
        "{}, {} {}",
        DAYS[st.wDayOfWeek as usize % 7],
        st.wDay,
        MONTHS[(st.wMonth as usize).saturating_sub(1) % 12],
    )
}

fn is_allowed_foreground_class(class: &str) -> bool {
    matches!(class, "WorkerW" | "Progman") || crate::identity::is_notch_class(class)
}

fn should_show() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return true;
    }
    let mut class = [0u16; 64];
    let len = unsafe { GetClassNameW(fg, &mut class) };
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&class[..len as usize]);
    is_allowed_foreground_class(&name)
}

fn work_area() -> Result<RECT> {
    let mut work = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;
    }
    Ok(work)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_time_and_date_in_english() {
        let st = SYSTEMTIME {
            wYear: 2026,
            wMonth: 11,
            wDayOfWeek: 6,
            wDay: 28,
            wHour: 14,
            wMinute: 5,
            ..Default::default()
        };
        assert_eq!(format_time(&st), "14:05");
        assert_eq!(format_date(&st), "Saturday, 28 November");
    }

    #[test]
    fn allows_only_desktop_and_notch_foreground_classes() {
        assert!(is_allowed_foreground_class("WorkerW"));
        assert!(is_allowed_foreground_class("Progman"));
        assert!(is_allowed_foreground_class("MARSNotch"));
        assert!(!is_allowed_foreground_class("Chrome_WidgetWin_1"));
        assert!(!is_allowed_foreground_class(""));
    }
}
