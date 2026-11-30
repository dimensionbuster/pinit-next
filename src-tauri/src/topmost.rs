//! Keeps image windows above everything else.
//!
//! Windows sometimes drops a window out of the topmost band (another app or a
//! shell restart re-orders the topmost windows, a fullscreen app takes over, …)
//! and the window then sits behind ordinary windows until the user clicks it.
//! A watchdog re-applies `HWND_TOPMOST` to any image window that has lost the
//! `WS_EX_TOPMOST` style, and `raise_all` brings every image window to the top
//! of the topmost band on demand. Neither activates a window (no focus steal).

use tauri::{AppHandle, Manager};

use crate::adapters::tauri_host::id_from_label;

/// How often the watchdog checks the image windows' topmost style.
const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1000);

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongW, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
        SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST,
    };

    pub fn is_topmost(hwnd: HWND) -> bool {
        // SAFETY: plain style query on a window handle owned by this process.
        let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        ex & WS_EX_TOPMOST != 0
    }

    /// Puts the window into (the top of) the topmost band without moving, sizing or activating it.
    pub fn make_topmost(hwnd: HWND) {
        // SAFETY: z-order change only; the handle belongs to this process.
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
}

/// Image windows (`img-*`) currently open.
fn image_windows(app: &AppHandle) -> Vec<tauri::WebviewWindow> {
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| id_from_label(label).is_some())
        .map(|(_, w)| w)
        .collect()
}

/// Brings every image window to the top of the topmost band (and back into it if it fell out).
pub fn raise_all(app: &AppHandle) -> usize {
    let windows = image_windows(app);
    #[cfg(windows)]
    for w in &windows {
        if let Ok(hwnd) = w.hwnd() {
            win::make_topmost(hwnd.0 as _);
        }
    }
    windows.len()
}

/// Starts the background watchdog that restores lost topmost styles.
pub fn start_watchdog(app: &AppHandle) {
    #[cfg(windows)]
    {
        let app = app.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(WATCH_INTERVAL);
                for w in image_windows(&app) {
                    if !w.is_visible().unwrap_or(false) {
                        continue;
                    }
                    if let Ok(hwnd) = w.hwnd() {
                        let hwnd = hwnd.0 as _;
                        if !win::is_topmost(hwnd) {
                            win::make_topmost(hwnd);
                        }
                    }
                }
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (app, WATCH_INTERVAL);
}
