//! In the version for tests, what the engine says goes into Android's own log.

use std::ffi::{CString, c_char, c_int};

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(kind: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

const WARN: c_int = 5;

#[derive(Default)]
pub struct Log(Vec<u8>);

impl std::io::Write for Log {
    fn write(&mut self, words: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(words);
        Ok(words.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        let words = String::from_utf8_lossy(&self.0).replace('\0', "");
        if let Ok(words) = CString::new(words.trim_end()) {
            // Both strings live until the call is over, and end with a zero.
            unsafe { __android_log_write(WARN, c"nacre".as_ptr(), words.as_ptr()) };
        }
    }
}
