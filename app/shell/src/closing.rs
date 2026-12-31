//! What happens when someone closes the window.
//!
//! On a Mac only the window goes, as with other apps there: messages and calls still arrive, and the
//! picture in the Dock brings it back. With app lock on, it asks for the passcode then. Elsewhere nothing
//! would show that the app still runs, so it ends. In a call the page asks first, on a Mac too: nobody
//! would see that others still hear them.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Emitter, Manager, State, WindowEvent};

#[derive(Default)]
pub struct InCall {
    on: AtomicBool,
    /// The page asks already whether it should end.
    asked: AtomicBool,
}

#[tauri::command]
pub fn in_call(on: bool, asked: bool, call: State<'_, InCall>) {
    call.on.store(on, Ordering::Relaxed);
    call.asked.store(asked, Ordering::Relaxed);
}

/// The person has left the call for it.
#[tauri::command]
pub fn close_app(app: tauri::AppHandle) {
    app.exit(0);
}

pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    let call = window.state::<InCall>();
    if call.on.load(Ordering::Relaxed) {
        // A second try ends the app, also when the page doesn't answer any more.
        if !call.asked.swap(true, Ordering::Relaxed) && window.emit("close_asked", ()).is_ok() {
            api.prevent_close();
            // The question stands in the window, and it can be minimized or lie behind others. The
            // taskbar closes it all the same.
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if window.is_fullscreen().unwrap_or(false) && window.set_fullscreen(false).is_ok() {
        // Hidden at once, it would leave its black space behind. Leaving that takes about a second.
        api.prevent_close();
        let _ = window.emit("window_hidden", ());
        let window = window.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            let _ = window.hide();
        });
        return;
    }
    #[cfg(target_os = "macos")]
    if window.hide().is_ok() {
        api.prevent_close();
        let _ = window.emit("window_hidden", ());
    }
}
