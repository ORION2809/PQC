//! What happens when someone closes the window.
//!
//! On a Mac only the window goes, as with other apps there: messages and calls still arrive, and the
//! picture in the Dock brings it back. With app lock on, it asks for the passcode then. Elsewhere nothing
//! would show that the app still runs, so it ends. In a call the page asks first, on a Mac too: nobody
//! would see that others still hear them. "Quit" in the menu of a Mac ends the app, so that asks as well, also
//! about files that haven't gone out.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Emitter, Manager, State, WindowEvent};

#[derive(Default)]
pub struct InCall {
    on: AtomicBool,
    /// Something is lost when the app ends, if not when its window goes.
    holds: AtomicBool,
    /// The page asks already whether it should end.
    asked: AtomicBool,
}

#[tauri::command]
pub fn in_call(on: bool, holds: bool, asked: bool, call: State<'_, InCall>) {
    call.on.store(on, Ordering::Relaxed);
    call.holds.store(holds, Ordering::Relaxed);
    call.asked.store(asked, Ordering::Relaxed);
}

/// The person has left the call for it.
#[tauri::command]
pub fn close_app(app: tauri::AppHandle) {
    app.exit(0);
}

/// "Quit" in the menu of a Mac, or Cmd+Q. The system's own entry ends the app at once.
#[cfg(target_os = "macos")]
pub fn quit_asks_first(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    let menu = Menu::default(app)?;
    let items = menu.items()?;
    let Some(first) = items.first().and_then(|item| item.as_submenu()) else {
        return Ok(());
    };
    let entries = first.items()?;
    if entries.is_empty() {
        return Ok(());
    }
    first.remove_at(entries.len() - 1)?;
    first.append(&MenuItem::with_id(
        app,
        "quit",
        "Quit Nacre",
        true,
        Some("Cmd+Q"),
    )?)?;
    app.set_menu(menu)?;
    app.on_menu_event(|app, event| {
        if event.id() == "quit" {
            quit(app);
        }
    });
    Ok(())
}

#[cfg(target_os = "macos")]
fn quit(app: &tauri::AppHandle) {
    let call = app.state::<InCall>();
    let holds = call.on.load(Ordering::Relaxed) || call.holds.load(Ordering::Relaxed);
    // A second try ends the app, also when the page doesn't answer any more.
    if holds
        && !call.asked.swap(true, Ordering::Relaxed)
        && let Some(window) = app.get_webview_window("main")
        && window.emit("close_asked", ()).is_ok()
    {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }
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
