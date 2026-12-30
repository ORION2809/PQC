//! A file that somebody sent isn't the person's own. Windows and a Mac ask before they start a
//! program that has the mark of having come from elsewhere, and Office opens such a document without
//! its macros. The browsers write that mark, so the app does as well.

use std::{io, path::Path};

/// Marks a file that is there already. Some places can't keep the mark, like a USB stick.
pub fn mark(file: &Path) -> io::Result<()> {
    if !std::fs::metadata(file)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    write(file)
}

#[cfg(not(target_os = "macos"))]
fn write(file: &Path) -> io::Result<()> {
    let mut mark = std::ffi::OsString::from(file);
    mark.push(":Zone.Identifier");
    // Three is the internet.
    std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n")
}

#[cfg(target_os = "macos")]
const MARK: &std::ffi::CStr = c"com.apple.quarantine";

#[cfg(target_os = "macos")]
fn write(file: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, time::SystemTime};

    let file = CString::new(file.as_os_str().as_bytes())?;
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    // A download that nobody has said yes to, when it came, and from which app.
    let value = format!("0081;{:08x};Nacre;", now.unwrap_or_default().as_secs());
    // SAFETY: both names end with a zero, and the value is as long as it says.
    let done = unsafe {
        libc::setxattr(
            file.as_ptr(),
            MARK.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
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
        #[cfg(target_os = "macos")]
        let said = {
            // The system's own tool has to read it.
            let mut ask = std::process::Command::new("xattr");
            let said = ask
                .args(["-p", "com.apple.quarantine"])
                .arg(&file)
                .output()
                .unwrap();
            String::from_utf8(said.stdout).unwrap()
        };
        #[cfg(not(target_os = "macos"))]
        let said = {
            let mut stream = file.clone().into_os_string();
            stream.push(":Zone.Identifier");
            let said = std::fs::read_to_string(&stream).unwrap();
            // Anywhere but on Windows it's a file of its own.
            #[cfg(not(windows))]
            std::fs::remove_file(&stream).unwrap();
            said
        };
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
        std::fs::remove_file(&file).unwrap();
        let mark = if cfg!(target_os = "macos") {
            "0081;"
        } else {
            "ZoneId=3"
        };
        assert!(said.lines().any(|line| line.starts_with(mark)), "{said}");
    }
}
