use std::cell::Cell;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_ISLAND_DISMISS: u32 = WM_APP + 4;

thread_local! {
    static TARGET: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static HOOKS: Cell<[Option<HHOOK>; 2]> = const { Cell::new([None; 2]) };
}

/// While open, the non-activating island listens for dismissal without taking focus.
/// The callbacks pass every input to Windows and retain no input data.
pub fn watch(target: Option<HWND>) {
    TARGET.set(target.unwrap_or_default());
    unsafe {
        for hook in HOOKS.replace([None; 2]).into_iter().flatten() {
            let _ = UnhookWindowsHookEx(hook);
        }
        if target.is_some() {
            let module = GetModuleHandleW(None).unwrap_or_default();
            let instance = HINSTANCE(module.0);
            HOOKS.set([
                SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), instance, 0).ok(),
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), instance, 0).ok(),
            ]);
        }
    }
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)
    {
        let island = TARGET.get();
        let point = (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt;
        let clicked = WindowFromPoint(point);
        if clicked != island && GetAncestor(clicked, GA_ROOT) != island {
            let _ = PostMessageW(island, WM_ISLAND_DISMISS, WPARAM(0), LPARAM(0));
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wparam.0 as u32 == WM_KEYDOWN {
        let key = (*(lparam.0 as *const KBDLLHOOKSTRUCT)).vkCode;
        if key == u32::from(VK_ESCAPE.0) {
            let _ = PostMessageW(TARGET.get(), WM_ISLAND_DISMISS, WPARAM(1), LPARAM(0));
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}
