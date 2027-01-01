//! The device secret: 32 random bytes in the system's own key storage.
//!
//! Without it the engine's files are useless, so a copied folder or a backup
//! of the phone can't be opened elsewhere. The storage is the Keychain on
//! Apple systems, the Credential Manager on Windows, the Secret Service on
//! Linux, and on Android a file that a hardware-backed Keystore key encrypts.
//!
//! The engine makes a new one when the passcode changes. While it does, the
//! storage holds the old one and the new one, see `vault.rs` there.

use nacre_engine::vault::{KeyStorage, Secret, one_after_the_other, random_secret, secrets_from};
use tauri::{AppHandle, Runtime, plugin::TauriPlugin};

type Problem = Box<dyn std::error::Error + Send + Sync>;

/// The app has files here, and the key storage has no key for them. A new one would open nothing, and
/// with the storage that the person used before, everything is there.
#[cfg_attr(target_os = "ios", allow(dead_code))]
#[derive(Debug)]
pub struct Gone;

impl std::fmt::Display for Gone {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        to.write_str("the key storage doesn't have the key of what is here")
    }
}

impl std::error::Error for Gone {}

/// With `anew`, one is made in any case.
pub async fn device_secrets(app: &AppHandle, anew: bool) -> Result<Vec<Secret>, Problem> {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || platform::load(&app, anew)).await?
}

pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    tauri::plugin::Builder::new("device-secret")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            platform::register(app, &api)?;
            let _ = (app, api);
            Ok(())
        })
        .build()
}

/// The key storage of this device, for the engine.
pub struct Storage(pub AppHandle);

impl KeyStorage for Storage {
    fn keep(&self, secrets: &[Secret]) -> Result<(), Problem> {
        platform::store(&self.0, &one_after_the_other(secrets))?;
        // Storage that forgets, or cuts it off, would lose every chat.
        let held = platform::load(&self.0, false)?;
        if held.len() != secrets.len() || !held.iter().zip(secrets).all(|(a, b)| **a == **b) {
            return Err("the key storage forgets what it's given".into());
        }
        Ok(())
    }
}

fn into_secrets(bytes: Vec<u8>) -> Result<Vec<Secret>, Problem> {
    secrets_from(bytes).ok_or_else(|| "the stored secret has the wrong length".into())
}

#[cfg(target_os = "ios")]
mod platform {
    use super::*;
    use security_framework::{
        access_control::{ProtectionMode, SecAccessControl},
        passwords::{PasswordOptions, generic_password, set_generic_password_options},
    };

    const NOT_FOUND: i32 = -25300;

    /// Ordinary Keychain items move to a new iPhone with an encrypted backup.
    /// This one stays: "this device only". It can be read after the first
    /// unlock, so that a call can still come in on a locked phone.
    pub fn load(app: &AppHandle, _anew: bool) -> Result<Vec<Secret>, Problem> {
        let item =
            || PasswordOptions::new_generic_password(&app.config().identifier, "device secret");
        match generic_password(item()) {
            Ok(bytes) => into_secrets(bytes),
            Err(error) if error.code() == NOT_FOUND => {
                let secret = random_secret();
                let mut new = item();
                new.set_access_control(SecAccessControl::create_with_protection(
                    Some(ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly),
                    0,
                )?);
                set_generic_password_options(&secret[..], new)?;
                // Storage that forgets would lose every chat at the next start.
                into_secrets(generic_password(item())?)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// It's there already, and keeps when it can be read.
    pub fn store(app: &AppHandle, secrets: &[u8]) -> Result<(), Problem> {
        let item = PasswordOptions::new_generic_password(&app.config().identifier, "device secret");
        Ok(set_generic_password_options(secrets, item)?)
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod platform {
    use super::*;

    /// Whether a new secret may be made. An app that was used here had one.
    fn may_make(app: &AppHandle, anew: bool) -> Result<(), Problem> {
        use tauri::Manager;
        let vault = app.path().app_local_data_dir()?.join("engine/vault.json");
        if !anew && vault.try_exists()? {
            return Err(Box::new(Gone));
        }
        Ok(())
    }

    pub fn load(app: &AppHandle, anew: bool) -> Result<Vec<Secret>, Problem> {
        // Test machines have no key storage. A release never looks at this.
        #[cfg(debug_assertions)]
        if let Some(file) = std::env::var_os("NACRE_TEST_SECRET_FILE") {
            return match std::fs::read(&file) {
                Ok(bytes) => into_secrets(bytes),
                Err(_) => {
                    may_make(app, anew)?;
                    let secret = random_secret();
                    std::fs::write(file, &secret[..])?;
                    Ok(vec![secret])
                }
            };
        }
        let name = &app.config().identifier;
        if get(name)?.is_none() {
            may_make(app, anew)?;
            set(name, &random_secret()[..])?;
        }
        keep_here(name);
        // Storage that forgets would lose every chat at the next start.
        into_secrets(get(name)?.ok_or("the key storage forgets what it's given")?)
    }

    pub fn store(app: &AppHandle, secrets: &[u8]) -> Result<(), Problem> {
        #[cfg(debug_assertions)]
        if let Some(file) = std::env::var_os("NACRE_TEST_SECRET_FILE") {
            return Ok(std::fs::write(file, secrets)?);
        }
        let name = &app.config().identifier;
        set(name, secrets)?;
        keep_here(name);
        Ok(())
    }

    fn keep_here(name: &str) {
        #[cfg(windows)]
        if let Err(error) = crate::credential::keep_here(name, USER) {
            tracing::warn!("Windows may take the app's key along to other computers: {error}");
        }
        let _ = name;
    }

    const USER: &str = "device secret";

    #[cfg(target_os = "linux")]
    fn get(name: &str) -> Result<Option<Vec<u8>>, Problem> {
        crate::desktop_keys::get(name, USER)
    }

    #[cfg(target_os = "linux")]
    fn set(name: &str, secret: &[u8]) -> Result<(), Problem> {
        crate::desktop_keys::set(name, USER, secret)
    }

    #[cfg(not(target_os = "linux"))]
    fn get(name: &str) -> Result<Option<Vec<u8>>, Problem> {
        match keyring::Entry::new(name, USER)?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn set(name: &str, secret: &[u8]) -> Result<(), Problem> {
        Ok(keyring::Entry::new(name, USER)?.set_secret(secret)?)
    }
}

#[cfg(target_os = "android")]
mod platform {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::Deserialize;
    use tauri::{
        Manager,
        plugin::{PluginApi, PluginHandle},
    };

    struct Keystore<R: Runtime>(PluginHandle<R>);

    #[derive(Deserialize)]
    struct Stored {
        secret: Option<String>,
    }

    pub fn register<R: Runtime>(
        app: &AppHandle<R>,
        api: &PluginApi<R, ()>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let handle = api.register_android_plugin("io.github.orion2809.nacre", "DeviceSecret")?;
        app.manage(Keystore(handle));
        Ok(())
    }

    pub fn load(app: &AppHandle, anew: bool) -> Result<Vec<Secret>, Problem> {
        let keystore = &app.state::<Keystore<tauri::Wry>>().0;
        match keystore.run_mobile_plugin::<Stored>("load", ()) {
            Ok(Stored {
                secret: Some(secret),
            }) => return into_secrets(STANDARD.decode(secret)?),
            Ok(Stored { secret: None }) => (),
            // The Keystore has lost its key, and nothing opens what was here.
            Err(error) if error.to_string().contains("KeyGone") => {
                if !anew {
                    return Err(Box::new(Gone));
                }
            }
            Err(error) => return Err(error.into()),
        }
        let secret = random_secret();
        store(app, &secret[..])?;
        Ok(vec![secret])
    }

    pub fn store(app: &AppHandle, secrets: &[u8]) -> Result<(), Problem> {
        let keystore = &app.state::<Keystore<tauri::Wry>>().0;
        let args = serde_json::json!({ "secret": STANDARD.encode(secrets) });
        let _: serde_json::Value = keystore.run_mobile_plugin("store", args)?;
        Ok(())
    }
}
