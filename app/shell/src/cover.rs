//! Covers the page while the app isn't in front.
//!
//! An iPhone takes a picture of every app that goes to the background. It shows it in the list of
//! open apps and keeps it in a file. That picture mustn't show a chat.

use std::{ptr::NonNull, sync::Mutex, time::Duration};

use block2::RcBlock;
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNotificationName};
use objc2_ui_kit::{
    UIApplication, UIApplicationDidEnterBackgroundNotification,
    UIApplicationState, UIApplicationWillEnterForegroundNotification, UIBackgroundTaskIdentifier,
    UIColor, UIDevice,
    UIStatusBarStyle, UIView, UIViewAutoresizing,
};

/// "NACR", so that the cover is found again.
const TAG: isize = 0x4e41_4352;

/// Has to be called on the main thread, as `setup` is.
pub fn install() {
    // SAFETY: UIKit sets these names before the app starts and never changes them.
    let (away, back) = unsafe {
        (
            UIApplicationDidEnterBackgroundNotification,
            UIApplicationWillEnterForegroundNotification,
        )
    };
    on(away, |main| {
        let_it_finish(main);
        for window in windows(main) {
            if window.viewWithTag(TAG).is_some() {
                continue;
            }
            let cover = UIView::initWithFrame(UIView::alloc(main), window.bounds());
            cover.setTag(TAG);
            cover.setBackgroundColor(Some(&UIColor::systemBackgroundColor()));
            cover.setAutoresizingMask(
                UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
            );
            window.addSubview(&cover);
        }
    });
    on(back, |main| {
        is_finished(main);
        // The page only now sees how long the app was away. Until it has locked, a chat would show. It says when it's
        // ready, and if it hangs or is gone the cover goes all the same.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            dispatch2::DispatchQueue::main().exec_async(uncover);
        });
    });
}

fn uncover() {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let app = UIApplication::sharedApplication(main);
    // They can have left again meanwhile.
    if app.applicationState() == UIApplicationState::Background {
        return;
    }
    for window in windows(main) {
        if let Some(cover) = window.viewWithTag(TAG) {
            cover.removeFromSuperview();
        }
    }
}

/// The page has looked whether it has to lock, and has drawn that.
#[tauri::command]
pub fn page_is_ready(app: tauri::AppHandle) {
    let _ = app.run_on_main_thread(uncover);
}

/// An iPhone stops an app a few seconds after it was left, and a message that was just sent would wait until it's
/// opened again. For half a minute it may go on.
fn let_it_finish(main: MainThreadMarker) {
    is_finished(main);
    let time_is_up = RcBlock::new(|| {
        // Whoever doesn't say so here is ended.
        if let Some(main) = MainThreadMarker::new() {
            is_finished(main);
        }
    });
    let app = UIApplication::sharedApplication(main);
    let task = app.beginBackgroundTaskWithExpirationHandler(Some(&time_is_up));
    *GOES_ON.lock().expect("not poisoned") = Some(task);
}

fn is_finished(main: MainThreadMarker) {
    let task = GOES_ON.lock().expect("not poisoned").take();
    if let Some(task) = task {
        UIApplication::sharedApplication(main).endBackgroundTask(task);
    }
}

static GOES_ON: Mutex<Option<UIBackgroundTaskIdentifier>> = Mutex::new(None);

/// `dark`: the page is dark at the top, whatever the system goes by, so the clock up there has to be light.
/// `at_ear`: they talk, and a cheek mustn't press anything. The screen goes off as long as something is close to it.
#[tauri::command]
pub fn phone_looks(app: tauri::AppHandle, dark: bool, at_ear: bool) {
    let _ = app.run_on_main_thread(move || {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let style = match dark {
            true => UIStatusBarStyle::LightContent,
            false => UIStatusBarStyle::DarkContent,
        };
        // Info.ios.plist says that the app decides this, and not each view.
        #[allow(deprecated)]
        UIApplication::sharedApplication(main).setStatusBarStyle_animated(style, true);
        UIDevice::currentDevice(main).setProximityMonitoringEnabled(at_ear);
    });
}

#[allow(deprecated)] // The app has one scene, and this names its windows on every version.
fn windows(main: MainThreadMarker) -> Vec<Retained<objc2_ui_kit::UIWindow>> {
    UIApplication::sharedApplication(main).windows().to_vec()
}

fn on(name: &NSNotificationName, then: impl Fn(MainThreadMarker) + 'static) {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        // UIKit posts these on the main thread, and without a queue the block runs there.
        if let Some(main) = MainThreadMarker::new() {
            then(main);
        }
    });
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: the block is only called on the thread that posts, which is the main one.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
    };
    // It watches for as long as the app runs.
    std::mem::forget(observer);
}
