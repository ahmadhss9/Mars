#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop_clock;
mod dashboard;
mod diagnostics;
mod droptarget;
mod identity;
mod island_input;
mod mascot;
mod notch_theme;
mod settings;
mod shell;
mod update;

use windows::core::Result;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

fn main() -> Result<()> {
    ada_core::store::init(identity::NAME);
    unsafe {
        SetCurrentProcessExplicitAppUserModelID(identity::APP_USER_MODEL_ID)?;
        let mutex = CreateMutexW(None, true, identity::INSTANCE_MUTEX)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !std::env::args_os().any(|arg| arg == "--background" || arg == "--startup") {
                shell::reopen_running();
            }
            return CloseHandle(mutex);
        }
        settings::initialize_privacy();
        diagnostics::log("MARS runtime started");
        // OLE (STA) on the UI thread: needed for drag-and-drop with the shelf.
        let result = OleInitialize(None).and_then(|()| {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let result = shell::run();
            OleUninitialize();
            result
        });
        let closed = CloseHandle(mutex);
        diagnostics::log(if result.is_ok() { "MARS runtime stopped" } else { "MARS runtime stopped after a Windows error" });
        result.and(closed)
    }
}
