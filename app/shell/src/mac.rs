//! What Tauri and its plugins leave out on a Mac. They are methods of classes that exist already, so they are added
//! to those.

use std::{ffi::CStr, sync::OnceLock};

use objc2::{
    ffi, msg_send,
    runtime::{AnyClass, AnyObject, Bool, Imp, Sel},
    sel,
};
use tauri::{AppHandle, Manager};

static APP: OnceLock<AppHandle> = OnceLock::new();
type Pressed = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
static PRESSED: OnceLock<Pressed> = OnceLock::new();

/// The system shows nothing for the app that is in front, unless it's asked to. That is also the one whose window was
/// just closed. The page says only what somebody doesn't see already.
unsafe extern "C-unwind" fn shows(
    _: *mut AnyObject,
    _: Sel,
    _: *mut AnyObject,
    _: *mut AnyObject,
) -> Bool {
    Bool::YES
}

/// A press on a notification brings the app to the front, but not a window that was closed.
unsafe extern "C-unwind" fn pressed(
    this: *mut AnyObject,
    what: Sel,
    center: *mut AnyObject,
    notification: *mut AnyObject,
) {
    if let Some(before) = PRESSED.get() {
        // SAFETY: it's the method that stood here before, with what it was called with.
        unsafe { before(this, what, center, notification) };
    }
    if let Some(app) = APP.get()
        && let Some(window) = app.get_webview_window("main")
    {
        let _ = window.show();
        crate::to_front(app);
    }
}

/// “Quit” in the Dock, and logging out. 0 is “not now”, 1 is “now”.
unsafe extern "C-unwind" fn may_end(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> usize {
    usize::from(!APP.get().is_some_and(crate::closing::asks_first))
}

fn add(class: &AnyClass, what: Sel, does: Imp, takes: &CStr) -> bool {
    let class = std::ptr::from_ref(class).cast_mut();
    // SAFETY: the class lives as long as the app, and each function has the parameters that its method is called with.
    unsafe { ffi::class_addMethod(class, what, does, takes.as_ptr()) }.as_bool()
}

/// On the main thread, before the first notification.
pub fn install(app: &AppHandle) -> Result<(), &'static str> {
    APP.set(app.clone()).map_err(|_| "it was done before")?;
    let center =
        AnyClass::get(c"NotificationCenterDelegate").ok_or("no class for notifications")?;
    // SAFETY: a function pointer, which is called with the types it really has.
    let shows = unsafe {
        std::mem::transmute::<
            unsafe extern "C-unwind" fn(
                *mut AnyObject,
                Sel,
                *mut AnyObject,
                *mut AnyObject,
            ) -> Bool,
            Imp,
        >(shows)
    };
    if !add(
        center,
        sel!(userNotificationCenter:shouldPresentNotification:),
        shows,
        c"B@:@@",
    ) {
        return Err("notifications in front can't be shown");
    }
    let press = center
        .instance_method(sel!(userNotificationCenter:didActivateNotification:))
        .ok_or("no method for a press")?;
    // SAFETY: both have the types of this method, and what stood there before is called from the new one.
    unsafe {
        let _ = PRESSED.set(std::mem::transmute::<Imp, Pressed>(press.implementation()));
        press.set_implementation(std::mem::transmute::<Pressed, Imp>(pressed));
    }
    let shared = AnyClass::get(c"NSApplication").ok_or("no class for the app")?;
    // SAFETY: on the main thread, and both answer with an object or nothing.
    let delegate: *mut AnyObject = unsafe {
        let shared: *mut AnyObject = msg_send![shared, sharedApplication];
        msg_send![shared, delegate]
    };
    // SAFETY: as above.
    let class = unsafe { delegate.as_ref() }
        .ok_or("nobody hears of the end")?
        .class();
    // SAFETY: a function pointer, which is called with the types it really has.
    let may_end = unsafe {
        std::mem::transmute::<
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize,
            Imp,
        >(may_end)
    };
    if !add(class, sel!(applicationShouldTerminate:), may_end, c"Q@:@") {
        return Err("the end can't be asked about");
    }
    Ok(())
}
