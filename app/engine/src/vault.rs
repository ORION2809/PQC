//! Where the key to everything on this device is kept.
//!
//! The databases on the device are encrypted with one random 32-byte key. The
//! key is stored wrapped, and unwrapping it takes the secret that the platform
//! holds for the app (Keychain, Keystore or the system's secret service) and,
//! when app lock is on, the passcode as well. A copied app folder is therefore
//! worthless without the device, and with app lock on also without the passcode.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD as B64};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use rand::Rng;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::disappearing::now;

pub type Secret = Zeroizing<[u8; 32]>;

const LABEL: &[u8] = b"nacre vault v1";

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("wrong passcode")]
    WrongPasscode,
    #[error("too many wrong tries")]
    Wait(Duration),
    #[error("the app’s key on this device can’t be opened")]
    Damaged,
    #[error("the app is already open")]
    InUse,
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Serialize, Deserialize)]
struct Sealed {
    nonce: String,
    data: String,
}

#[derive(Serialize, Deserialize)]
struct KeyFile {
    version: u8,
    /// Salt for the passcode. Only there when app lock is on.
    passcode_salt: Option<String>,
    key: Sealed,
    /// Wrong passcodes since the last right one.
    #[serde(default)]
    wrong_tries: u32,
    /// When the first of them came, by the clock of this device.
    #[serde(default)]
    wrong_since: Option<u64>,
}

/// Somebody tried passcodes, some time before the right one came.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Tried {
    pub times: u32,
    pub since: u64,
}

/// Whoever mistypes their own passcode has it right soon after, and knows it.
const OWN_SLIP: u64 = 2 * 60 * 1000;

fn tried(times: u32, since: Option<u64>, now: u64) -> Option<Tried> {
    let since = since.filter(|since| times > 0 && now.abs_diff(*since) > OWN_SLIP)?;
    Some(Tried { times, since })
}

pub struct Vault {
    dir: PathBuf,
    /// Locked as long as this is open.
    _only_one: Option<fs::File>,
    device_secret: Secret,
    /// When the wait after a wrong passcode began. Starting the app begins it
    /// anew, because a clock that keeps running until then can be changed.
    waiting_since: Mutex<Instant>,
    /// What the user hasn't heard yet.
    tried: Mutex<Option<Tried>>,
}

/// How long to wait after this many wrong passcodes in a row.
fn pause(wrong_tries: u32) -> Duration {
    match wrong_tries.checked_sub(5) {
        None => Duration::ZERO,
        Some(more) => Duration::from_secs((30 << more.min(5)).min(15 * 60)),
    }
}

/// On Linux other people who use this computer could look into a new folder. Everything in it is
/// encrypted, but its sizes and times say when somebody writes and how much.
#[cfg(unix)]
fn only_for_me(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(error) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)) {
        tracing::warn!("Others on this computer may see the app's folder: {error}");
    }
}

impl Vault {
    pub fn new(dir: &Path, device_secret: Secret) -> Result<Self, VaultError> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        only_for_me(dir);
        let only_one = only_one(dir)?;
        // Left over if the app ended while it wrote. The one for the key could be from before app
        // lock was on.
        for entry in fs::read_dir(dir)?.flatten() {
            if entry.path().extension().is_some_and(|end| end == "tmp") {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            _only_one: only_one,
            device_secret,
            waiting_since: Mutex::new(Instant::now()),
            tried: Mutex::default(),
        })
    }

    fn key_file(&self) -> PathBuf {
        self.dir.join("vault.json")
    }

    fn read(&self) -> Result<Option<KeyFile>, VaultError> {
        match fs::read(self.key_file()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| VaultError::Damaged),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Is a passcode needed to open the vault?
    pub fn has_passcode(&self) -> Result<bool, VaultError> {
        Ok(self
            .read()?
            .is_some_and(|file| file.passcode_salt.is_some()))
    }

    /// Open the vault, or make it on first use.
    pub fn open(&self, passcode: Option<&str>) -> Result<Secret, VaultError> {
        // One try at a time.
        let mut waiting_since = self.waiting_since.lock().expect("not poisoned");
        let Some(mut file) = self.read()? else {
            // A new key would open nothing of what is here.
            if self.is_used()? {
                return Err(VaultError::Damaged);
            }
            let key = random_secret();
            self.write(&key, None)?;
            return Ok(key);
        };
        let Some(salt) = &file.passcode_salt else {
            let wrapping = self.wrapping_key(None)?;
            return unwrap_key(&wrapping, &file.key)?.ok_or(VaultError::Damaged);
        };
        let salt = B64.decode(salt).map_err(|_| VaultError::Damaged)?;
        let passcode = passcode.ok_or(VaultError::WrongPasscode)?;
        let left = pause(file.wrong_tries).saturating_sub(waiting_since.elapsed());
        if !left.is_zero() {
            return Err(VaultError::Wait(left));
        }
        // Counted before it's checked, so that stopping the app in between
        // doesn't save a try.
        let (before, since) = (file.wrong_tries, file.wrong_since);
        file.wrong_tries = before.saturating_add(1);
        file.wrong_since = since.or_else(|| Some(now()));
        self.store(&file)?;
        let wrapping = self.wrapping_key(Some((passcode, &salt)))?;
        let Some(key) = unwrap_key(&wrapping, &file.key)? else {
            *waiting_since = Instant::now();
            return Err(VaultError::WrongPasscode);
        };
        // Whoever tries a few each day never has to wait, because the right one ends the count. So the
        // user hears of it.
        if let Some(tried) = tried(before, since, now()) {
            *self.tried.lock().expect("not poisoned") = Some(tried);
        }
        (file.wrong_tries, file.wrong_since) = (0, None);
        self.store(&file)?;
        Ok(key)
    }

    /// The wrong passcodes that came before the right one, once.
    pub fn take_tried(&self) -> Option<Tried> {
        self.tried.lock().expect("not poisoned").take()
    }

    /// Is there anything in the folder that was encrypted with the key?
    fn is_used(&self) -> Result<bool, VaultError> {
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.ends_with("store") || path.extension().is_some_and(|end| end == "sealed") {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Turn app lock on, change its passcode, or turn it off with `None`.
    pub fn set_passcode(&self, key: &Secret, passcode: Option<&str>) -> Result<(), VaultError> {
        // A try at the same moment would write the old file back when it's counted.
        let _guard = self.waiting_since.lock().expect("not poisoned");
        self.write(key, passcode)
    }

    /// Start with a new key and without a passcode. What the old key closed stays closed for good.
    pub fn start_over(&self) -> Result<Secret, VaultError> {
        let _guard = self.waiting_since.lock().expect("not poisoned");
        let key = random_secret();
        self.write(&key, None)?;
        Ok(key)
    }

    fn write(&self, key: &Secret, passcode: Option<&str>) -> Result<(), VaultError> {
        let salt = passcode.map(|_| {
            let mut salt = [0u8; 16];
            rand::rng().fill_bytes(&mut salt);
            salt
        });
        let wrapping = self.wrapping_key(passcode.zip(salt.as_ref().map(|s| s.as_slice())))?;
        let file = KeyFile {
            version: 1,
            passcode_salt: salt.map(|salt| B64.encode(salt)),
            key: seal(&wrapping, b"store key", &**key),
            wrong_tries: 0,
            wrong_since: None,
        };
        self.store(&file)
    }

    fn store(&self, file: &KeyFile) -> Result<(), VaultError> {
        let bytes = serde_json::to_vec(file).expect("valid JSON");
        write_atomically(&self.key_file(), &bytes)
    }

    fn wrapping_key(&self, passcode: Option<(&str, &[u8])>) -> Result<Secret, VaultError> {
        let mut input = Zeroizing::new(self.device_secret.to_vec());
        if let Some((passcode, salt)) = passcode {
            // 64 MiB and three passes: about a quarter of a second on a phone.
            let params = Params::new(64 * 1024, 3, 1, Some(32)).expect("valid parameters");
            let mut stretched = Zeroizing::new([0u8; 32]);
            Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
                .hash_password_into(passcode.as_bytes(), salt, &mut *stretched)
                .map_err(|_| VaultError::Damaged)?;
            input.extend_from_slice(&*stretched);
        }
        let mut output = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(None, &input)
            .expand(LABEL, &mut *output)
            .expect("short output");
        Ok(output)
    }

    /// Store something small, encrypted with the vault's key.
    pub fn save<T: Serialize>(
        &self,
        key: &Secret,
        name: &str,
        value: &T,
    ) -> Result<(), VaultError> {
        let plain = Zeroizing::new(serde_json::to_vec(value).expect("valid JSON"));
        let sealed = seal(key, name.as_bytes(), &plain);
        let bytes = serde_json::to_vec(&sealed).expect("valid JSON");
        write_atomically(&self.dir.join(format!("{name}.sealed")), &bytes)
    }

    pub fn load<T: DeserializeOwned>(
        &self,
        key: &Secret,
        name: &str,
    ) -> Result<Option<T>, VaultError> {
        let bytes = match fs::read(self.dir.join(format!("{name}.sealed"))) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let sealed: Sealed = serde_json::from_slice(&bytes).map_err(|_| VaultError::Damaged)?;
        let plain = open(key, name.as_bytes(), &sealed).ok_or(VaultError::Damaged)?;
        serde_json::from_slice(&plain)
            .map(Some)
            .map_err(|_| VaultError::Damaged)
    }

    pub fn remove(&self, name: &str) -> Result<(), VaultError> {
        match fs::remove_file(self.dir.join(format!("{name}.sealed"))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

/// Two programs with one folder would use the same keys for different messages. The first one may
/// still be on its way out.
fn only_one(dir: &Path) -> Result<Option<fs::File>, VaultError> {
    let mut options = fs::OpenOptions::new();
    let file = options.write(true).create(true).truncate(false);
    let file = file.open(dir.join("in-use"))?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(fs::TryLockError::WouldBlock) => return Err(VaultError::InUse),
            // Some file systems have no locks.
            Err(fs::TryLockError::Error(error)) => {
                tracing::warn!("The folder can't be locked: {error}");
                return Ok(None);
            }
        }
    }
}

pub fn random_secret() -> Secret {
    let mut key = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(&mut *key);
    key
}

/// The store key, or nothing if this isn't what it was wrapped with.
fn unwrap_key(wrapping: &Secret, sealed: &Sealed) -> Result<Option<Secret>, VaultError> {
    let Some(key) = open(wrapping, b"store key", sealed) else {
        return Ok(None);
    };
    let key = key.as_slice().try_into().map_err(|_| VaultError::Damaged)?;
    Ok(Some(Zeroizing::new(key)))
}

fn seal(key: &Secret, label: &[u8], plain: &[u8]) -> Sealed {
    let mut nonce = [0u8; 24];
    rand::rng().fill_bytes(&mut nonce);
    let data = XChaCha20Poly1305::new((&**key).into())
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: plain,
                aad: label,
            },
        )
        .expect("short enough to encrypt");
    Sealed {
        nonce: B64.encode(nonce),
        data: B64.encode(data),
    }
}

fn open(key: &Secret, label: &[u8], sealed: &Sealed) -> Option<Zeroizing<Vec<u8>>> {
    let nonce: [u8; 24] = B64.decode(&sealed.nonce).ok()?.try_into().ok()?;
    let data = B64.decode(&sealed.data).ok()?;
    XChaCha20Poly1305::new((&**key).into())
        .decrypt(
            (&nonce).into(),
            Payload {
                msg: &data,
                aad: label,
            },
        )
        .ok()
        .map(Zeroizing::new)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    let temporary = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(bytes)?;
    // On the disk before it takes the place of the old one. A power cut would leave neither.
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)?;
    #[cfg(unix)]
    if let Some(folder) = path.parent() {
        fs::File::open(folder)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_open_only_once_and_nothing_half_written_stays() {
        let dir = tempfile::tempdir().unwrap();
        let device = random_secret();
        let first = Vault::new(dir.path(), device.clone()).unwrap();
        first.open(None).unwrap();
        fs::write(dir.path().join("vault.tmp"), "a key without a passcode").unwrap();
        let second = Vault::new(dir.path(), device.clone());
        assert!(matches!(second, Err(VaultError::InUse)));
        drop(first);
        Vault::new(dir.path(), device).unwrap();
        assert!(!dir.path().join("vault.tmp").exists());
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_on_the_computer_can_look_into_the_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let _vault = Vault::new(dir.path(), random_secret()).unwrap();
        let mode = fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn passcode_and_device_are_both_needed() {
        let dir = tempfile::tempdir().unwrap();
        let device = random_secret();
        let vault = Vault::new(dir.path(), device.clone()).unwrap();
        let key = vault.open(None).unwrap();
        assert_eq!(*vault.open(None).unwrap(), *key);
        assert!(!vault.has_passcode().unwrap());

        vault.save(&key, "session", &"token").unwrap();
        assert!(
            !String::from_utf8_lossy(&fs::read(dir.path().join("session.sealed")).unwrap())
                .contains("token")
        );

        vault.set_passcode(&key, Some("4821")).unwrap();
        assert!(matches!(vault.open(None), Err(VaultError::WrongPasscode)));
        assert!(matches!(
            vault.open(Some("4822")),
            Err(VaultError::WrongPasscode)
        ));
        assert_eq!(*vault.open(Some("4821")).unwrap(), *key);

        // The folder on another device, with the right passcode.
        drop(vault);
        let stolen = Vault::new(dir.path(), random_secret()).unwrap();
        assert!(stolen.open(Some("4821")).is_err());
        drop(stolen);
        let vault = Vault::new(dir.path(), device).unwrap();

        vault.set_passcode(&key, None).unwrap();
        assert_eq!(*vault.open(None).unwrap(), *key);
        assert_eq!(
            vault.load::<String>(&key, "session").unwrap().as_deref(),
            Some("token")
        );
    }
    #[test]
    fn wrong_passcodes_make_the_next_try_wait() {
        let dir = tempfile::tempdir().unwrap();
        let device = random_secret();
        let vault = Vault::new(dir.path(), device.clone()).unwrap();
        let key = vault.open(None).unwrap();
        vault.set_passcode(&key, Some("271828")).unwrap();

        for _ in 0..4 {
            assert!(matches!(
                vault.open(Some("wrong")),
                Err(VaultError::WrongPasscode)
            ));
        }
        // The right one starts the count again.
        assert_eq!(*vault.open(Some("271828")).unwrap(), *key);
        for _ in 0..5 {
            assert!(matches!(
                vault.open(Some("wrong")),
                Err(VaultError::WrongPasscode)
            ));
        }
        assert!(matches!(
            vault.open(Some("271828")),
            Err(VaultError::Wait(_))
        ));
        // Starting the app again doesn't end the wait.
        drop(vault);
        let vault = Vault::new(dir.path(), device).unwrap();
        assert!(matches!(vault.open(None), Err(VaultError::WrongPasscode)));
        assert!(matches!(
            vault.open(Some("271828")),
            Err(VaultError::Wait(_))
        ));
        // When it's over, the right one opens and the next wrong one waits longer.
        *vault.waiting_since.lock().unwrap() = Instant::now() - Duration::from_secs(31);
        assert!(matches!(
            vault.open(Some("wrong")),
            Err(VaultError::WrongPasscode)
        ));
        *vault.waiting_since.lock().unwrap() = Instant::now() - Duration::from_secs(31);
        assert!(matches!(
            vault.open(Some("271828")),
            Err(VaultError::Wait(_))
        ));
        *vault.waiting_since.lock().unwrap() = Instant::now() - Duration::from_secs(61);
        assert_eq!(*vault.open(Some("271828")).unwrap(), *key);
        assert_eq!(pause(4), Duration::ZERO);
        assert_eq!(pause(u32::MAX), Duration::from_secs(15 * 60));
    }

    #[test]
    fn a_new_passcode_waits_for_a_try_that_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path(), random_secret()).unwrap();
        let key = vault.open(None).unwrap();
        vault.set_passcode(&key, Some("271828")).unwrap();
        let before = fs::read(vault.key_file()).unwrap();
        std::thread::scope(|scope| {
            // As long as someone tries a passcode, `open` holds this.
            let trying = vault.waiting_since.lock().unwrap();
            let change = scope.spawn(|| vault.set_passcode(&key, Some("314159")));
            std::thread::sleep(Duration::from_secs(3));
            assert_eq!(fs::read(vault.key_file()).unwrap(), before);
            drop(trying);
            change.join().unwrap().unwrap();
        });
        assert_eq!(*vault.open(Some("314159")).unwrap(), *key);
    }

    #[test]
    fn a_missing_key_file_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path(), random_secret()).unwrap();
        let key = vault.open(None).unwrap();
        vault.save(&key, "session", &"token").unwrap();
        fs::remove_file(vault.key_file()).unwrap();
        assert!(matches!(vault.open(None), Err(VaultError::Damaged)));
        assert!(!vault.key_file().exists());

        vault.remove("session").unwrap();
        fs::create_dir(dir.path().join("store")).unwrap();
        assert!(matches!(vault.open(None), Err(VaultError::Damaged)));
        fs::remove_dir(dir.path().join("store")).unwrap();
        vault.open(None).unwrap();
    }

    #[test]
    fn whoever_tried_passcodes_before_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path(), random_secret()).unwrap();
        let key = vault.open(None).unwrap();
        vault.set_passcode(&key, Some("271828")).unwrap();
        for wrong in ["111111", "123456"] {
            assert!(vault.open(Some(wrong)).is_err());
        }
        let count = |vault: &Vault| vault.read().unwrap().unwrap().wrong_since;
        let first = count(&vault).unwrap();
        // The owner's own slip a moment ago is no news.
        vault.open(Some("271828")).unwrap();
        assert_eq!((vault.take_tried(), count(&vault)), (None, None));

        assert!(vault.open(Some("111111")).is_err());
        let mut file = vault.read().unwrap().unwrap();
        file.wrong_since = Some(first - 60 * 60 * 1000);
        vault.store(&file).unwrap();
        assert!(vault.open(Some("123456")).is_err());
        vault.open(Some("271828")).unwrap();
        let since = first - 60 * 60 * 1000;
        assert_eq!(vault.take_tried(), Some(Tried { times: 2, since }));
        assert_eq!(vault.take_tried(), None);
        vault.open(Some("271828")).unwrap();
        assert_eq!(vault.take_tried(), None);
    }

    #[test]
    fn a_key_file_from_before_wrong_tries_were_counted_opens() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new(dir.path(), random_secret()).unwrap();
        let key = vault.open(None).unwrap();
        vault.set_passcode(&key, Some("4821")).unwrap();
        let mut file: serde_json::Value =
            serde_json::from_slice(&fs::read(vault.key_file()).unwrap()).unwrap();
        file.as_object_mut().unwrap().remove("wrong_tries").unwrap();
        fs::write(vault.key_file(), file.to_string()).unwrap();
        assert_eq!(*vault.open(Some("4821")).unwrap(), *key);
    }
}
