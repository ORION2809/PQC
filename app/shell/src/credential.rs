//! Windows' Credential Manager can take an entry along to every computer of a company that the same
//! person signs in to, and keeps it on the company's server for that. The app's folder stays on
//! this one, and so should the key to it.

use std::{io, ptr::null_mut};

use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW,
};

/// Let an entry stay on this computer. The library that writes it has no choice for that.
pub fn keep_here(service: &str, user: &str) -> io::Result<()> {
    change(service, user, |entry| {
        let roams = entry.Persist != CRED_PERSIST_LOCAL_MACHINE;
        entry.Persist = CRED_PERSIST_LOCAL_MACHINE;
        roams
    })
}

/// Read an entry, and write it again if `edit` says so.
fn change(service: &str, user: &str, edit: impl Fn(&mut CREDENTIALW) -> bool) -> io::Result<()> {
    // The name that the library gives it.
    let name = format!("{user}.{service}");
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut entry: *mut CREDENTIALW = null_mut();
    // SAFETY: the name ends with a zero. Windows makes the entry, and it's used only until it's
    // given back.
    unsafe {
        if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut entry) == 0 {
            return Err(io::Error::last_os_error());
        }
        let written = !edit(&mut *entry) || CredWriteW(entry, 0) != 0;
        let error = io::Error::last_os_error();
        // The secret is in there.
        let blob = (*entry).CredentialBlob;
        for at in 0..(*entry).CredentialBlobSize as usize {
            blob.add(at).write_volatile(0);
        }
        CredFree(entry.cast());
        if written { Ok(()) } else { Err(error) }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn the_key_stays_on_this_computer() {
        let (service, user) = ("io.github.orion2809.nacre.test", "device secret");
        let entry = keyring::Entry::new(service, user).unwrap();
        entry
            .set_secret(b"thirty-two bytes that nobody has")
            .unwrap();
        let persist = || {
            let seen = Cell::new(0);
            change(service, user, |entry| {
                seen.set(entry.Persist);
                false
            })
            .unwrap();
            seen.get()
        };
        assert_ne!(persist(), CRED_PERSIST_LOCAL_MACHINE);
        for _ in 0..2 {
            keep_here(service, user).unwrap();
            assert_eq!(persist(), CRED_PERSIST_LOCAL_MACHINE);
            let secret = entry.get_secret().unwrap();
            assert_eq!(secret, b"thirty-two bytes that nobody has");
        }
        entry.delete_credential().unwrap();
        assert!(keep_here(service, user).is_err());
    }
}
