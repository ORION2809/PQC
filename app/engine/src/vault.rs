//! Where the key to everything on this device is kept.
//!
//! The databases on the device are encrypted with one random 32-byte key. The
//! key is stored wrapped, and unwrapping it takes the secret that the platform
//! holds for the app (Keychain, Keystore or the system's secret service) and,
//! when app lock is on, the passcode as well. A copied app folder is therefore
//! worthless without the device, and with app lock on also without the passcode.

use std::{
    fs, io,
    path::{Path, PathBuf},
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

pub type Secret = Zeroizing<[u8; 32]>;

const LABEL: &[u8] = b"nacre vault v1";

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("wrong passcode")]
    WrongPasscode,
    #[error("the app’s key on this device can’t be opened")]
    Damaged,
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
}

pub struct Vault {
    dir: PathBuf,
    device_secret: Secret,
}

impl Vault {
    pub fn new(dir: &Path, device_secret: Secret) -> Result<Self, VaultError> {
        fs::create_dir_all(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
            device_secret,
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
        let Some(file) = self.read()? else {
            let key = random_secret();
            self.write(&key, None)?;
            return Ok(key);
        };
        let salt = file
            .passcode_salt
            .as_deref()
            .map(|salt| B64.decode(salt).map_err(|_| VaultError::Damaged))
            .transpose()?;
        let failure = if salt.is_some() {
            VaultError::WrongPasscode
        } else {
            VaultError::Damaged
        };
        if salt.is_some() && passcode.is_none() {
            return Err(VaultError::WrongPasscode);
        }
        let wrapping = self.wrapping_key(passcode.zip(salt.as_deref()))?;
        let key = open(&wrapping, b"store key", &file.key).ok_or(failure)?;
        Ok(Zeroizing::new(
            key.as_slice().try_into().map_err(|_| VaultError::Damaged)?,
        ))
    }

    /// Turn app lock on, change its passcode, or turn it off with `None`.
    pub fn set_passcode(&self, key: &Secret, passcode: Option<&str>) -> Result<(), VaultError> {
        self.write(key, passcode)
    }

    /// Start with a new key and without a passcode. What the old key closed stays closed for good.
    pub fn start_over(&self) -> Result<Secret, VaultError> {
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
        };
        write_atomically(
            &self.key_file(),
            &serde_json::to_vec(&file).expect("valid JSON"),
        )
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

pub fn random_secret() -> Secret {
    let mut key = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(&mut *key);
    key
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
    // On the disk before it takes the old one's place: a phone can lose its power at any moment.
    let mut file = fs::File::create(&temporary)?;
    io::Write::write_all(&mut file, bytes)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    }
    Ok(fs::rename(temporary, path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let stolen = Vault::new(dir.path(), random_secret()).unwrap();
        assert!(stolen.open(Some("4821")).is_err());

        vault.set_passcode(&key, None).unwrap();
        assert_eq!(*vault.open(None).unwrap(), *key);
        assert_eq!(
            vault.load::<String>(&key, "session").unwrap().as_deref(),
            Some("token")
        );
    }
}
