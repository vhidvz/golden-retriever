//! The person signs out, shuts down or restarts without choosing Quit. The system tells every
//! program and gives it a few seconds; his life is saved then, instead of losing what happened since
//! the last half-minute save.
//!
//! Linux ends a session with a signal. Windows sends `WM_ENDSESSION` to every top-level window, also
//! a hidden one, and the windowing layer below us does not pass it on, so the panel's window is
//! subclassed for that one message.

use crate::AppState;
use crate::log::info;
use std::sync::Arc;
use tauri::{AppHandle, Manager};

/// Saves for the last time. Safe to call more than once; the normal exit path calls it again.
fn save_now(app: &AppHandle) {
    if let Some(state) = app.try_state::<Arc<AppState>>() {
        state.life.shut_down();
    }
}

#[cfg(unix)]
pub fn watch(app: &AppHandle) {
    use tokio::signal::unix::{SignalKind, signal};
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let (Ok(mut terminate), Ok(mut hang_up), Ok(mut interrupt)) =
            (signal(SignalKind::terminate()), signal(SignalKind::hangup()), signal(SignalKind::interrupt()))
        else {
            crate::log::warning!("the end of the session cannot be heard; Quit saves as before");
            return;
        };
        tokio::select! {
            _ = terminate.recv() => {}
            _ = hang_up.recv() => {}
            _ = interrupt.recv() => {}
        }
        info!("the session is ending");
        // Saved here, not only on the way out: the event loop may already have lost its display.
        save_now(&app);
        app.exit(0);
    });
}

#[cfg(windows)]
pub fn watch(app: &AppHandle) {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_ENDSESSION;

    static APP: OnceLock<AppHandle> = OnceLock::new();

    unsafe extern "system" fn heard(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
        // A zero wParam means that the person or another program stopped the shutdown.
        if message == WM_ENDSESSION && wparam != 0 {
            info!("the session is ending");
            if let Some(app) = APP.get() {
                save_now(app);
            }
        }
        // SAFETY: called by the system on the window's own thread with the message it is passing.
        unsafe { DefSubclassProc(window, message, wparam, lparam) }
    }

    let _ = APP.set(app.clone());
    let Some(Ok(handle)) = app.get_webview_window("panel").map(|panel| panel.hwnd()) else {
        crate::log::warning!("the end of the session cannot be heard; Quit saves as before");
        return;
    };
    // SAFETY: called from setup on the main thread, which owns the panel's window; `heard` is a
    // static function and the window outlives the app's event loop.
    if unsafe { SetWindowSubclass(handle.0 as HWND, Some(heard), 1, 0) } == 0 {
        crate::log::warning!("the end of the session cannot be heard; Quit saves as before");
    }
}
