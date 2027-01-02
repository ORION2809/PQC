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
    /// It asks about the window and not about the app.
    #[cfg(target_os = "macos")]
    window: AtomicBool,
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
    #[cfg(target_os = "macos")]
    if app.state::<InCall>().window.swap(false, Ordering::Relaxed)
        && let Some(window) = app.get_webview_window("main")
    {
        return hide(&window.as_ref().window());
    }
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
    if !asks_first(app) {
        app.exit(0);
    }
}

/// Whether the page asks now if the app should really end.
#[cfg(target_os = "macos")]
pub fn asks_first(app: &tauri::AppHandle) -> bool {
    let call = app.state::<InCall>();
    let holds = call.on.load(Ordering::Relaxed) || call.holds.load(Ordering::Relaxed);
    // A second try ends the app, also when the page doesn't answer any more.
    if holds
        && !call.asked.swap(true, Ordering::Relaxed)
        && let Some(window) = app.get_webview_window("main")
        && window.emit("close_asked", "app").is_ok()
    {
        call.window.store(false, Ordering::Relaxed);
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return true;
    }
    false
}

/// The app goes on without it.
#[cfg(target_os = "macos")]
fn hide(window: &tauri::Window) {
    if window.is_fullscreen().unwrap_or(false) && window.set_fullscreen(false).is_ok() {
        // Hidden at once, it would leave its black space behind. Leaving that takes about a second.
        let _ = window.emit("window_hidden", ());
        let window = window.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            let _ = window.hide();
        });
    } else if window.hide().is_ok() {
        let _ = window.emit("window_hidden", ());
    }
}

/// Signing out of Windows, or shutting it down. It asks each window, and without this one the app would be gone without a
/// word. Windows shows the reason then, with “Shut down anyway” beside it.
#[cfg(windows)]
pub mod at_the_end {
    use std::sync::atomic::Ordering;

    use tauri::Manager;
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy},
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::{ENDSESSION_CRITICAL, WM_ENDSESSION, WM_QUERYENDSESSION},
        },
    };

    use super::InCall;

    type Why = Box<dyn Fn() -> Option<&'static str>>;

    pub fn asks_first(app: &tauri::AppHandle) {
        let Some(Ok(window)) = app.get_webview_window("main").map(|window| window.hwnd()) else {
            return;
        };
        let app = app.clone();
        watch(
            window.0,
            Box::new(move || {
                let call = app.state::<InCall>();
                // The page says “on” for a call as well as for what would be lost, and `holds` only for what Windows
                // needn't tell apart.
                let is_something =
                    call.on.load(Ordering::Relaxed) || call.holds.load(Ordering::Relaxed);
                is_something.then_some(
                    "You’re in a call, or something you wrote or recorded isn’t sent yet.",
                )
            }),
        );
    }

    /// Has to run on the thread of the window.
    fn watch(window: HWND, why: Why) {
        // It's there as long as the app.
        let why = Box::into_raw(Box::new(why)) as usize;
        // Safety: the window is there, and `hears` gets what it expects for as long as the window is.
        if unsafe { SetWindowSubclass(window, Some(hears), 1, why) } == 0 {
            tracing::warn!("Windows ends the app without asking");
        }
    }

    unsafe extern "system" fn hears(
        window: HWND,
        message: u32,
        first: WPARAM,
        second: LPARAM,
        _: usize,
        why: usize,
    ) -> LRESULT {
        // Safety: `watch` gave it, and it's never taken away.
        let why = unsafe { &*(why as *const Why) };
        // Windows ends everything in any case if it's out of something.
        let must = second as u32 & ENDSESSION_CRITICAL != 0;
        if message == WM_QUERYENDSESSION
            && !must
            && let Some(why) = why()
        {
            let why: Vec<u16> = why.encode_utf16().chain([0]).collect();
            // Safety: the window is this thread's, and the words end with a zero.
            unsafe { ShutdownBlockReasonCreate(window, why.as_ptr()) };
            return 0;
        }
        // Nothing holds it any more, or the person has decided to stay.
        if message == WM_QUERYENDSESSION || message == WM_ENDSESSION && first == 0 {
            // Safety: the window is this thread's.
            unsafe { ShutdownBlockReasonDestroy(window) };
        }
        // Safety: that's what was asked, unchanged.
        unsafe { DefSubclassProc(window, message, first, second) }
    }

    #[cfg(test)]
    mod tests {
        use std::{
            ptr::{null, null_mut},
            rc::Rc,
            sync::atomic::AtomicBool,
        };

        use windows_sys::{
            Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SendMessageW},
            w,
        };

        use super::*;

        #[test]
        fn windows_waits_only_while_something_would_be_lost() {
            // Safety: a window that nobody sees, of a kind that every system has.
            let window = unsafe {
                CreateWindowExW(
                    0,
                    w!("STATIC"),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(!window.is_null());
            let holds = Rc::new(AtomicBool::new(false));
            let this = holds.clone();
            watch(
                window,
                Box::new(move || {
                    this.load(Ordering::Relaxed)
                        .then_some("A message isn’t sent yet.")
                }),
            );
            // Safety: the window is there.
            let may_end = |how: u32| unsafe {
                SendMessageW(window, WM_QUERYENDSESSION, 0, how as LPARAM) != 0
            };
            assert!(may_end(0));
            holds.store(true, Ordering::Relaxed);
            assert!(!may_end(0));
            assert!(may_end(ENDSESSION_CRITICAL));
            holds.store(false, Ordering::Relaxed);
            assert!(may_end(0));
            // Safety: as above.
            unsafe { DestroyWindow(window) };
        }
    }
}

pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    let call = window.state::<InCall>();
    if call.on.load(Ordering::Relaxed) {
        // A second try ends the app, also when the page doesn't answer any more.
        if !call.asked.swap(true, Ordering::Relaxed) && window.emit("close_asked", "window").is_ok()
        {
            api.prevent_close();
            #[cfg(target_os = "macos")]
            call.window.store(true, Ordering::Relaxed);
            // The question stands in the window, and it can be minimized or lie behind others. The
            // taskbar closes it all the same.
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        return;
    }
    #[cfg(target_os = "macos")]
    {
        api.prevent_close();
        hide(window);
    }
}
