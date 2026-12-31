//! Windows keeps a list of what was copied, and can take it to the person's other computers through
//! Microsoft. Emptying the clipboard doesn't empty that list. These marks keep the recovery key out
//! of both, and out of programs that keep such a list and respect them.
//! <https://learn.microsoft.com/windows/win32/dataxchg/clipboard-formats#cloud-clipboard-and-clipboard-history-formats>

use std::{
    io,
    ptr::null_mut,
    sync::atomic::{AtomicU32, Ordering},
    thread::sleep,
    time::Duration,
};

use windows_sys::{
    Win32::{
        Foundation::{GlobalFree, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    },
    w,
};

const UNICODE_TEXT: u32 = 13;
/// The number of what was on the clipboard when the key was. Another one means that something else was copied.
static SECRET: AtomicU32 = AtomicU32::new(0);

struct Open;

impl Drop for Open {
    fn drop(&mut self) {
        // Safety: this opened it.
        unsafe { CloseClipboard() };
    }
}

/// The marks go in first, so that nobody ever sees the text without them.
pub fn copy_secret(window: HWND, text: &str) -> io::Result<()> {
    copy_with_marks(window, text)?;
    // Safety: it only asks for a number.
    SECRET.store(unsafe { GetClipboardSequenceNumber() }, Ordering::Relaxed);
    Ok(())
}

/// The app ends. The key goes, if it's still there.
pub fn clear_secret() {
    let number = SECRET.swap(0, Ordering::Relaxed);
    // Safety: as above.
    if number == 0 || number != unsafe { GetClipboardSequenceNumber() } {
        return;
    }
    if let Ok(_open) = open(null_mut()) {
        // Safety: the clipboard is open.
        unsafe { EmptyClipboard() };
    }
}

fn copy_with_marks(window: HWND, text: &str) -> io::Result<()> {
    let _open = open(window)?;
    // Safety: the clipboard is open, and the names end with a zero.
    let marks = unsafe {
        if EmptyClipboard() == 0 {
            return Err(io::Error::last_os_error());
        }
        [
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
            RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
        ]
    };
    for mark in marks {
        if mark == 0 {
            return Err(io::Error::last_os_error());
        }
        put(mark, &0u32.to_ne_bytes())?;
    }
    let text: Vec<u8> = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_ne_bytes)
        .collect();
    put(UNICODE_TEXT, &text)
}

/// Another program can have it open for a moment.
fn open(window: HWND) -> io::Result<Open> {
    for _ in 0..20 {
        // Safety: the window is the app's own, or none.
        if unsafe { OpenClipboard(window) } != 0 {
            return Ok(Open);
        }
        sleep(Duration::from_millis(10));
    }
    Err(io::Error::last_os_error())
}

fn put(format: u32, bytes: &[u8]) -> io::Result<()> {
    // Safety: the memory is as long as what is written into it, and it belongs to the system once
    // the clipboard has taken it.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if memory.is_null() {
            return Err(io::Error::last_os_error());
        }
        let place = GlobalLock(memory).cast::<u8>();
        if !place.is_null() {
            place.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            GlobalUnlock(memory);
            if !SetClipboardData(format, memory).is_null() {
                return Ok(());
            }
        }
        let error = io::Error::last_os_error();
        GlobalFree(memory);
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::{
        System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable},
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
    };

    use super::*;

    #[test]
    fn a_copied_secret_is_there_and_carries_the_marks() {
        const KEY: &str = "EsTc 5rR3 – ключ";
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
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!window.is_null());
        copy_secret(window, KEY).unwrap();
        // Safety: the clipboard is open, and what it gives ends with a zero.
        let read = |format: u32| unsafe {
            let memory = GetClipboardData(format);
            assert!(!memory.is_null());
            GlobalLock(memory)
        };
        {
            let _open = open(window).unwrap();
            let text = read(UNICODE_TEXT).cast::<u16>();
            let letters = KEY.encode_utf16().count();
            // Safety: as above.
            let text = unsafe { std::slice::from_raw_parts(text, letters + 1) };
            assert_eq!(String::from_utf16(&text[..letters]).unwrap(), KEY);
            assert_eq!(text[letters], 0);
            for name in [
                w!("CanIncludeInClipboardHistory"),
                w!("CanUploadToCloudClipboard"),
            ] {
                // Safety: the name ends with a zero, and the mark is four bytes long.
                let mark = unsafe { RegisterClipboardFormatW(name) };
                assert_eq!(unsafe { read(mark).cast::<u32>().read_unaligned() }, 0);
            }
        }
        // Safety: the names end with a zero, and the window is this test's own.
        unsafe {
            let monitors =
                RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
            assert_ne!(IsClipboardFormatAvailable(monitors), 0);
            DestroyWindow(window);
        }
    }
}
