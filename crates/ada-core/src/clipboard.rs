//! Win32 clipboard helpers (UTF-16 text read/write, sequence number and
//! history-exclusion detection).

use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

const CF_UNICODETEXT: u32 = 13;
const EXCLUDE_FORMAT: windows::core::PCWSTR = w!("ExcludeClipboardContentFromMonitorProcessing");

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open_clipboard() -> bool {
    for attempt in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    false
}

/// Reads plain UTF-16 text (`CF_UNICODETEXT`) from the clipboard.
pub fn get_text() -> Option<String> {
    if !open_clipboard() {
        return None;
    }
    let _guard = ClipboardGuard;
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
        let mem = HGLOBAL(handle.0);
        let units = GlobalSize(mem) / 2;
        if units == 0 {
            return None;
        }
        let ptr = GlobalLock(mem) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, units);
        let end = slice.iter().position(|&c| c == 0).unwrap_or(units);
        let text = String::from_utf16_lossy(&slice[..end]);
        let _ = GlobalUnlock(mem);
        Some(text)
    }
}

/// Writes `text` to the clipboard as UTF-16 (`CF_UNICODETEXT`).
pub fn set_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let Some(bytes) = wide.len().checked_mul(std::mem::size_of::<u16>()) else {
        return false;
    };
    let Ok(mem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }) else {
        return false;
    };
    unsafe {
        let ptr = GlobalLock(mem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(mem);
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(mem);

        if !open_clipboard() {
            let _ = GlobalFree(mem);
            return false;
        }
        let _guard = ClipboardGuard;
        if EmptyClipboard().is_err() {
            let _ = GlobalFree(mem);
            return false;
        }
        if SetClipboardData(CF_UNICODETEXT, HANDLE(mem.0)).is_err() {
            let _ = GlobalFree(mem);
            return false;
        }
    }
    true
}

/// Returns the system clipboard sequence number.
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// True when the clipboard carries the monitor-exclusion format set by password managers.
pub fn excluded_from_history() -> bool {
    unsafe {
        let fmt = RegisterClipboardFormatW(EXCLUDE_FORMAT);
        fmt != 0 && IsClipboardFormatAvailable(fmt).is_ok()
    }
}
