//! Desktops on Linux have programs that keep a list of what was copied, some of them on the disk.
//! They leave out what says that it's a password.

use gtk::{Clipboard, TargetEntry, TargetFlags, gdk};

/// What KDE's Klipper asks for, and others by now.
const HINT: &str = "x-kde-passwordManagerHint";

/// False if the system didn't take it.
pub fn copy_secret(text: &str) -> bool {
    let words = ["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"];
    let entry = |name, which| TargetEntry::new(name, TargetFlags::empty(), which);
    let mut targets = words.map(|name| entry(name, 0)).to_vec();
    targets.push(entry(HINT, 1));
    let text = text.to_owned();
    Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_with_data(&targets, move |_, data, which| {
        if which == 1 {
            data.set(&data.target(), 8, b"secret");
        } else {
            data.set_text(&text);
        }
    })
}
