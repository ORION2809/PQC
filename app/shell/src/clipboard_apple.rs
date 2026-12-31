//! What is copied on a Mac or an iPhone can be pasted on the person's other Apple devices, and goes
//! to them over the air. The recovery key stays on this one, and programs that keep a list of what
//! was copied are told that it's a secret.

/// The number of what was on the clipboard when the key was. Another one means that something else was copied.
#[cfg(target_os = "macos")]
static SECRET: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(-1);

/// The app ends. The key goes, if it's still there.
#[cfg(target_os = "macos")]
pub fn clear_secret() {
    let board = objc2_app_kit::NSPasteboard::generalPasteboard();
    if SECRET.swap(-1, std::sync::atomic::Ordering::Relaxed) == board.changeCount() {
        board.clearContents();
    }
}

/// False if the system didn't take it.
#[cfg(target_os = "macos")]
pub fn copy_secret(text: &str) -> bool {
    use objc2_app_kit::{NSPasteboard, NSPasteboardContentsOptions, NSPasteboardTypeString};
    use objc2_foundation::{NSString, ns_string};

    let board = NSPasteboard::generalPasteboard();
    board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
    // <https://nspasteboard.org>
    board.setString_forType(ns_string!(""), ns_string!("org.nspasteboard.ConcealedType"));
    // SAFETY: AppKit sets this name before the app starts and never changes it.
    let kind = unsafe { NSPasteboardTypeString };
    let is_there = board.setString_forType(&NSString::from_str(text), kind);
    SECRET.store(board.changeCount(), std::sync::atomic::Ordering::Relaxed);
    is_there
}

/// Away after ten minutes, in case the app is gone by then and can't empty the clipboard.
#[cfg(target_os = "ios")]
pub fn copy_secret(text: &str) -> bool {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSArray, NSDate, NSDictionary, NSNumber, NSString, ns_string};
    use objc2_ui_kit::{
        UIPasteboard, UIPasteboardOptionExpirationDate, UIPasteboardOptionLocalOnly,
    };

    let text = NSString::from_str(text);
    let item: [&AnyObject; 1] = [&text];
    let item = NSDictionary::from_slices(&[ns_string!("public.utf8-plain-text")], &item);
    let (here, end) = (
        NSNumber::new_bool(true),
        NSDate::dateWithTimeIntervalSinceNow(600.0),
    );
    let wishes: [&AnyObject; 2] = [&here, &end];
    // SAFETY: UIKit sets these names before the app starts and never changes them. The item is a
    // text, and the wishes are of the kinds that they have to be.
    unsafe {
        let names = [
            UIPasteboardOptionLocalOnly,
            UIPasteboardOptionExpirationDate,
        ];
        let wishes = NSDictionary::from_slices(&names, &wishes);
        UIPasteboard::generalPasteboard()
            .setItems_options(&NSArray::from_retained_slice(&[item]), &wishes);
    }
    true
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::ns_string;

    #[test]
    fn a_copied_secret_is_there_and_says_that_it_is_one() {
        assert!(super::copy_secret("EsTc 5rR3 – ключ"));
        let board = NSPasteboard::generalPasteboard();
        // SAFETY: as above.
        let text = board.stringForType(unsafe { NSPasteboardTypeString });
        assert_eq!(text.unwrap().to_string(), "EsTc 5rR3 – ключ");
        let secret = ns_string!("org.nspasteboard.ConcealedType");
        assert!(board.stringForType(secret).is_some());

        super::clear_secret();
        assert!(board.stringForType(secret).is_none());
        // What somebody copied since then stays.
        assert!(super::copy_secret("EsTc"));
        board.clearContents();
        board.setString_forType(ns_string!("Milk"), secret);
        super::clear_secret();
        assert!(board.stringForType(secret).is_some());
    }
}
