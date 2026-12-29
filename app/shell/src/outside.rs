//! A file that somebody sent isn't the person's own. Windows asks before it starts a program that has
//! the mark of having come from elsewhere, and Office opens such a document without its macros. The
//! browsers write that mark, so the app does as well.
//!
//! On a Mac the system does it for the app (`LSFileQuarantineEnabled` in Info.plist).

use std::{ffi::OsString, fs, io, path::Path};

/// Marks a file that is there already. Some places can't keep the mark, like a USB stick.
pub fn mark(file: &Path) -> io::Result<()> {
    if !fs::metadata(file)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut mark = OsString::from(file);
    mark.push(":Zone.Identifier");
    // Three is the internet.
    fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n")
}

#[cfg(test)]
mod tests {
    use super::mark;

    #[test]
    fn a_saved_file_says_that_it_came_from_elsewhere() {
        let file = std::env::temp_dir().join(format!("nacre-mark-{}.txt", std::process::id()));
        assert!(mark(&file).is_err());
        assert!(!file.exists());
        std::fs::write(&file, "hello").unwrap();
        mark(&file).unwrap();
        let mut stream = file.clone().into_os_string();
        stream.push(":Zone.Identifier");
        let said = std::fs::read_to_string(&stream).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
        std::fs::remove_file(&file).unwrap();
        // Anywhere but on Windows it's a file of its own.
        let _ = std::fs::remove_file(&stream);
        assert!(said.lines().any(|line| line == "ZoneId=3"));
    }
}
