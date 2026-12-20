//! Logout, restart, shutdown and update restarts on Windows. They send WM_QUERYENDSESSION, which
//! winit leaves to DefWindowProc: that agrees and the app is killed without asking.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_NCDESTROY, WM_QUERYENDSESSION};

const SUBCLASS_ID: usize = 1;

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();
/// A session end was held back because work was unsaved.
static QUIT: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// What ending the session now would lose. Only window's thread sets and reads, window procedure included.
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

/// Tell Windows what ending a session now would lose, `None` = nothing. Call on windows thread.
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
