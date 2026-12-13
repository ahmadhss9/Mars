//! Live camera and microphone usage from Windows' capability consent store.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, UNIX_EPOCH};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::gfx::{Align, Color, DrawCtx, Point, Rect, TextStyle, Weight};
use crate::pages::{Activity, Host, Mouse, Page};
use crate::theme;
use crate::worker::{self, Waker};

const CONSENT_STORE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capability {
    Camera,
    Microphone,
}

impl Capability {
    fn icon(self) -> &'static str {
        match self {
            Self::Camera => "\u{E722}",
            Self::Microphone => "\u{E720}",
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Camera => theme::ACCENT,
            Self::Microphone => theme::WARN,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Usage {
    name: String,
    capability: Capability,
    started: u64,
}

fn app_name(key: &str, non_packaged: bool) -> String {
    if non_packaged {
        let file = key.rsplit(['#', '\\']).next().unwrap_or(key);
        file.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(file).to_string()
    } else {
        key.split('_').next().unwrap_or(key).rsplit('.').next().unwrap_or(key).to_string()
    }
}

fn in_use(start: u64, stop: u64) -> bool {
    start != 0 && stop == 0
}

fn elapsed_label(start: u64) -> String {
    let now = UNIX_EPOCH.elapsed().unwrap_or_default().as_secs();
    let secs = now.saturating_sub((start / 10_000_000).saturating_sub(11_644_473_600));
    if secs < 60 {
        format!("for {secs} sec")
    } else if secs < 3600 {
        format!("for {} min", secs / 60)
    } else {
        format!("for {} hr", secs / 3600)
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { let _ = RegCloseKey(self.0); }
    }
}

fn open_key(parent: HKEY, name: &str) -> windows::core::Result<Key> {
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut key = HKEY::default();
    unsafe { RegOpenKeyExW(parent, PCWSTR(name.as_ptr()), 0, KEY_READ, &mut key).ok()?; }
    Ok(Key(key))
}

fn subkeys(key: &Key) -> windows::core::Result<Vec<String>> {
    let mut names = Vec::new();
    loop {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(key.0, names.len() as u32, PWSTR(name.as_mut_ptr()), &mut len,
                None, PWSTR::null(), None, None)
        };
        if status == ERROR_NO_MORE_ITEMS {
            return Ok(names);
        }
        status.ok()?;
        names.push(String::from_utf16_lossy(&name[..len as usize]));
    }
}

fn qword(key: &Key, name: PCWSTR) -> Option<u64> {
    let mut value = 0u64;
    let mut kind = REG_VALUE_TYPE::default();
    let mut len = 8;
    let status = unsafe {
        RegQueryValueExW(key.0, name, None, Some(&mut kind),
            Some((&mut value as *mut u64).cast()), Some(&mut len))
    };
    (status.is_ok() && kind == REG_QWORD && len == 8).then_some(value)
}

fn scan_apps(key: &Key, capability: Capability, non_packaged: bool, usages: &mut Vec<Usage>) -> windows::core::Result<()> {
    for name in subkeys(key)? {
        let app = match open_key(key.0, &name) {
            Ok(app) => app,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => continue,
            Err(e) => return Err(e),
        };
        if !non_packaged && name.eq_ignore_ascii_case("NonPackaged") {
            scan_apps(&app, capability, true, usages)?;
        } else if let (Some(start), Some(stop)) = (
            qword(&app, w!("LastUsedTimeStart")), qword(&app, w!("LastUsedTimeStop")),
        ) {
            if in_use(start, stop) {
                usages.push(Usage { name: app_name(&name, non_packaged), capability, started: start });
            }
        }
    }
    Ok(())
}

fn scan() -> windows::core::Result<Vec<Usage>> {
    let root = open_key(HKEY_CURRENT_USER, CONSENT_STORE)?;
    let mut usages = Vec::new();
    for (name, capability) in [("webcam", Capability::Camera), ("microphone", Capability::Microphone)] {
        match open_key(root.0, name) {
            Ok(key) => scan_apps(&key, capability, false, &mut usages)?,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {}
            Err(e) => return Err(e),
        }
    }
    usages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(usages)
}

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

fn watch(tx: &Sender<Option<Vec<Usage>>>, stop: &Receiver<()>, waker: Waker) -> windows::core::Result<()> {
    let event = Event(unsafe { CreateEventW(None, false, false, None)? });
    let root = open_key(HKEY_CURRENT_USER, CONSENT_STORE)?;
    loop {
        // Arm before scanning so changes during the scan trigger another pass.
        unsafe {
            RegNotifyChangeKeyValue(root.0, true,
                REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME, event.0, true).ok()?;
        }
        let usages = scan()?;
        if tx.send(Some(usages)).is_err() {
            return Ok(());
        }
        waker.wake();
        loop {
            if stop.try_recv() != Err(mpsc::TryRecvError::Empty) {
                return Ok(());
            }
            let result = unsafe { WaitForSingleObject(event.0, 5000) };
            if result == WAIT_OBJECT_0 {
                break;
            }
            if result != WAIT_TIMEOUT {
                return Err(windows::core::Error::from_win32());
            }
        }
    }
}

pub struct PrivacyPage {
    rx: Receiver<Option<Vec<Usage>>>,
    _stop: Sender<()>,
    usages: Vec<Usage>,
    ready: bool,
    offset: usize,
}

impl PrivacyPage {
    pub fn new(waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        worker::spawn("privacy", move || {
            loop {
                if watch(&tx, &stop_rx, waker).is_ok() {
                    break;
                }
                if tx.send(scan().ok()).is_err() {
                    break;
                }
                waker.wake();
                if stop_rx.recv_timeout(RETRY_INTERVAL) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
        });
        Self { rx, _stop: stop_tx, usages: Vec::new(), ready: false, offset: 0 }
    }
}

impl Page for PrivacyPage {
    fn title(&self) -> String {
        "Camera & mic".to_string()
    }

    fn poll(&mut self) -> bool {
        let mut redraw = false;
        while let Ok(usages) = self.rx.try_recv() {
            self.ready = usages.is_some();
            self.usages = usages.unwrap_or_default();
            self.offset = self.offset.min(self.usages.len().saturating_sub(1));
            redraw = true;
        }
        redraw
    }

    fn tick(&mut self) -> bool {
        !self.usages.is_empty()
    }

    fn activity(&self) -> Option<Activity> {
        (!self.usages.is_empty()).then_some(Activity { priority: 40, width: 170.0 })
    }

    fn draw_activity(&mut self, ctx: &mut DrawCtx, band: Rect) {
        let Some(first) = self.usages.first() else { return; };
        let mut x = band.x + 8.0;
        for capability in [Capability::Camera, Capability::Microphone] {
            if self.usages.iter().any(|u| u.capability == capability) {
                ctx.fill_circle(Point { x: x + 2.0, y: band.center().y }, 2.5, capability.color());
                ctx.text(capability.icon(), Rect::new(x + 7.0, band.y, 18.0, band.h), TextStyle::icon(14.0, capability.color()));
                x += 28.0;
            }
        }
        let count = self.usages.iter().map(|u| &u.name).collect::<std::collections::BTreeSet<_>>().len();
        let label = if count > 1 { format!("{} +{}", first.name, count - 1) } else { first.name.clone() };
        if band.right() - x > 24.0 {
            ctx.text(&label, Rect::new(x + 3.0, band.y, (band.right() - x - 11.0).max(0.0), band.h),
                TextStyle::new(12.0, Weight::Medium, theme::TEXT));
        }
    }

    fn draw(&mut self, ctx: &mut DrawCtx, area: Rect) {
        if self.usages.is_empty() {
            let label = if self.ready { "Camera and microphone are not in use" } else { "Camera and microphone status unavailable" };
            ctx.text(label, area, TextStyle::new(12.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center));
            return;
        }
        ctx.push_clip(area);
        for (i, usage) in self.usages.iter().skip(self.offset).enumerate() {
            let y = area.y + i as f32 * 27.0;
            if y >= area.bottom() { break; }
            ctx.text(usage.capability.icon(), Rect::new(area.x, y, 24.0, 25.0), TextStyle::icon(16.0, usage.capability.color()));
            ctx.text(&usage.name, Rect::new(area.x + 32.0, y, (area.w - 124.0).max(0.0), 25.0),
                TextStyle::new(13.0, Weight::Medium, theme::TEXT));
            ctx.text(&elapsed_label(usage.started), Rect::new(area.right() - 88.0, y, 88.0, 25.0),
                TextStyle::new(11.0, Weight::Regular, theme::TEXT_DIM).align(Align::Right));
        }
        ctx.pop_clip();
    }

    fn on_mouse(&mut self, ev: Mouse, area: Rect, _host: &mut Host) -> bool {
        if let Mouse::Wheel(_, delta) = ev {
            let visible = (area.h / 27.0).floor().max(1.0) as usize;
            let old = self.offset;
            self.offset = if delta > 0.0 { self.offset.saturating_sub(1) } else { self.offset.saturating_add(1) };
            self.offset = self.offset.min(self.usages.len().saturating_sub(visible));
            return old != self.offset;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_names() {
        assert_eq!(app_name("C:#Program Files#Discord#Discord.exe", true), "Discord");
        assert_eq!(app_name(r"C:\Apps\app.test.exe", true), "app.test");
        assert_eq!(app_name("C:#Apps#tool", true), "tool");
        assert_eq!(app_name("Microsoft.WindowsCamera_8wekyb3d8bbwe", false), "WindowsCamera");
        assert_eq!(app_name("Discord_publisher", false), "Discord");
        assert_eq!(app_name("Simple", false), "Simple");
    }

    #[test]
    fn active_requires_start_and_no_stop() {
        assert!(in_use(123, 0));
        assert!(!in_use(0, 0));
        assert!(!in_use(123, 456));
        assert!(!in_use(0, 456));
    }

    #[test]
    fn filetime_elapsed() {
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
        assert_eq!(elapsed_label((now + 11_644_473_600 - 180) * 10_000_000), "for 3 min");
    }
}
