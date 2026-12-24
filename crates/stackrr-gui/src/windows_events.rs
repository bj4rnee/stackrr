//! Window messages on Windows that winit does not handle the way stackrr needs:
//! - WM_QUERYENDSESSION (logout, restart, shutdown, updates): DefWindowProc agrees and the app is
//!   killed without asking.
//! - WM_SETTINGCHANGE: the accent may be new and winit resets the title bar to the system theme.
//! - WM_THEMECHANGED: DWM keeps the old title bar colors of an inactive window until it is activated.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, PostMessageW, SendMessageW, WM_APP, WM_NCACTIVATE, WM_NCDESTROY, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_THEMECHANGED,
};

const SUBCLASS_ID: usize = 1;
/// Posted after WM_THEMECHANGED, so it arrives once winit has set the new title bar theme.
const REPAINT_TITLE_BAR: u32 = WM_APP + 0x5a1;

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();
/// A session end was held back because work was unsaved.
static QUIT: AtomicBool = AtomicBool::new(false);
static SETTINGS: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// What ending the session now would lose. Only the window's thread uses it, as does its window procedure.
    static REASON: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Start listening on the app window.
pub fn listen(cc: &eframe::CreationContext) {
    let Ok(RawWindowHandle::Win32(h)) = cc.window_handle().map(|h| h.as_raw()) else { return };
    let _ = CONTEXT.set(cc.egui_ctx.clone());
    // SAFETY: live window of this thread. The subclass goes with the window on WM_NCDESTROY.
    if unsafe { SetWindowSubclass(h.hwnd.get() as HWND, Some(subclass), SUBCLASS_ID, 0) } != 0 {
        WINDOW.store(h.hwnd.get(), Ordering::Relaxed);
    }
}

unsafe extern "system" fn subclass(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        // FALSE keeps the session. Windows lists the app with the reason and the quit question
        // waits behind Cancel. "Shut down anyway" kills the app.
        WM_QUERYENDSESSION if REASON.get().is_some() => {
            QUIT.store(true, Ordering::Relaxed);
            if let Some(ctx) = CONTEXT.get() {
                ctx.request_repaint();
            }
            return 0;
        }
        WM_SETTINGCHANGE => {
            SETTINGS.store(true, Ordering::Relaxed);
            if let Some(ctx) = CONTEXT.get() {
                ctx.request_repaint();
            }
        }
        WM_THEMECHANGED => {
            // SAFETY: posts to this window.
            unsafe { PostMessageW(hwnd, REPAINT_TITLE_BAR, 0, 0) };
        }
        // Active, then inactive again: DWM draws new title bar. An active window gets that from egui.
        REPAINT_TITLE_BAR => {
            // SAFETY: plain messages to this window.
            unsafe {
                if GetForegroundWindow() != hwnd {
                    SendMessageW(hwnd, WM_NCACTIVATE, 1, 0);
                    SendMessageW(hwnd, WM_NCACTIVATE, 0, 0);
                }
            }
            return 0;
        }
        WM_NCDESTROY => {
            WINDOW.store(0, Ordering::Relaxed);
            // SAFETY: removes the subclass installed in `listen`.
            unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) };
        }
        _ => {}
    }
    // SAFETY: forwards the message unchanged to winit's window procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Whether a session end was held back for unsaved work since last call.
pub fn take_quit() -> bool {
    QUIT.swap(false, Ordering::Relaxed)
}

/// Whether Windows settings changed since the last call.
pub fn take_settings_changed() -> bool {
    SETTINGS.swap(false, Ordering::Relaxed)
}

/// Tell Windows what ending a session now would lose, `None` = nothing. Call on a window's thread.
pub fn set_unsaved(reason: Option<&'static str>) {
    if REASON.replace(reason) == reason {
        return;
    }
    let hwnd = WINDOW.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return;
    }
    // SAFETY: window of this thread and a NUL-terminated string.
    unsafe {
        ShutdownBlockReasonDestroy(hwnd);
        if let Some(r) = reason {
            let wide: Vec<u16> = r.encode_utf16().chain([0]).collect();
            ShutdownBlockReasonCreate(hwnd, wide.as_ptr());
        }
    }
}
