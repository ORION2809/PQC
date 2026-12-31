//! What happens when someone closes the window.
//!
//! On a Mac only the window goes, as with other apps there: messages and calls still arrive, and the
//! picture in the Dock brings it back. Elsewhere nothing would show that the app still runs, so it
//! ends. In a call the page asks first.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Manager, State, WindowEvent};

#[derive(Default)]
pub struct InCall(AtomicBool);

#[tauri::command]
pub fn in_call(on: bool, call: State<'_, InCall>) {
    call.0.store(on, Ordering::Relaxed);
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
    #[cfg(target_os = "macos")]
    if window.hide().is_ok() {
        api.prevent_close();
    }
    #[cfg(not(target_os = "macos"))]
    if window.state::<InCall>().0.swap(false, Ordering::Relaxed) {
        // A second try closes it, also when the page doesn't answer any more.
        use tauri::Emitter;
        if window.emit("close_asked", ()).is_ok() {
            api.prevent_close();
        }
    }
}
