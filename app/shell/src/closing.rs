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
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if window.hide().is_ok() {
        api.prevent_close();
        let _ = window.emit("window_hidden", ());
    }
}
