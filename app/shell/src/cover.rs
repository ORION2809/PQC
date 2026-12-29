//! Covers the page while the app isn't in front.
//!
//! An iPhone takes a picture of every app that goes to the background. It shows it in the list of
//! open apps and keeps it in a file. That picture mustn't show a chat.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNotificationName};
use objc2_ui_kit::{
    UIApplication, UIApplicationDidEnterBackgroundNotification,
    UIApplicationWillEnterForegroundNotification, UIColor, UIView, UIViewAutoresizing,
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
        for window in windows(main) {
            if let Some(cover) = window.viewWithTag(TAG) {
                cover.removeFromSuperview();
            }
        }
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
