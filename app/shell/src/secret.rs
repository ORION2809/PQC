//! The device secret: 32 random bytes in the system's own key storage.
//!
//! Without it the engine's files are useless, so a copied folder or a backup
//! of the phone can't be opened elsewhere. The storage is the Keychain on
//! Apple systems, the Credential Manager on Windows, the Secret Service on
//! Linux, and on Android a file that a hardware-backed Keystore key encrypts.

use nacre_engine::vault::{Secret, random_secret};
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
pub async fn device_secret(app: &AppHandle, anew: bool) -> Result<Secret, Problem> {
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

fn into_secret(bytes: &[u8]) -> Result<Secret, Problem> {
    let mut secret = random_secret();
    if bytes.len() != secret.len() {
        return Err("the stored secret has the wrong length".into());
    }
    secret.copy_from_slice(bytes);
    Ok(secret)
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
    pub fn load(app: &AppHandle, _anew: bool) -> Result<Secret, Problem> {
        let item =
            || PasswordOptions::new_generic_password(&app.config().identifier, "device secret");
        match generic_password(item()) {
            Ok(bytes) => into_secret(&bytes),
            Err(error) if error.code() == NOT_FOUND => {
                let secret = random_secret();
                let mut new = item();
                new.set_access_control(SecAccessControl::create_with_protection(
                    Some(ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly),
                    0,
                )?);
                set_generic_password_options(&secret[..], new)?;
                // Storage that forgets would lose every chat at the next start.
                into_secret(&generic_password(item())?)
            }
            Err(error) => Err(error.into()),
        }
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

    pub fn load(app: &AppHandle, anew: bool) -> Result<Secret, Problem> {
        // Test machines have no key storage. A release never looks at this.
        #[cfg(debug_assertions)]
        if let Some(file) = std::env::var_os("NACRE_TEST_SECRET_FILE") {
            return match std::fs::read(&file) {
                Ok(bytes) => into_secret(&bytes),
                Err(_) => {
                    may_make(app, anew)?;
                    let secret = random_secret();
                    std::fs::write(file, &secret[..])?;
                    Ok(secret)
                }
            };
        }
        let name = &app.config().identifier;
        if get(name)?.is_none() {
            may_make(app, anew)?;
            set(name, &random_secret()[..])?;
        }
        #[cfg(windows)]
        if let Err(error) = crate::credential::keep_here(name, USER) {
            tracing::warn!("Windows may take the app's key along to other computers: {error}");
        }
        // Storage that forgets would lose every chat at the next start.
        into_secret(&get(name)?.ok_or("the key storage forgets what it's given")?)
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

    pub fn load(app: &AppHandle, anew: bool) -> Result<Secret, Problem> {
        let keystore = &app.state::<Keystore<tauri::Wry>>().0;
        match keystore.run_mobile_plugin::<Stored>("load", ()) {
            Ok(Stored {
                secret: Some(secret),
            }) => return into_secret(&STANDARD.decode(secret)?),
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
        let args = serde_json::json!({ "secret": STANDARD.encode(&secret[..]) });
        let _: serde_json::Value = keystore.run_mobile_plugin("store", args)?;
        Ok(secret)
    }
}
