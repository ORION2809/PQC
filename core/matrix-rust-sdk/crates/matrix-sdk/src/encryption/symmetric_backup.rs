//! A room key backup on the server that a quantum computer can't open.
//!
//! See [`matrix_sdk_base::crypto::backups::symmetric`] for how a room key is
//! encrypted. This module moves those room keys to and from the server, with
//! the key backup API that every Matrix server has.

use std::collections::BTreeMap;

use matrix_sdk_base::crypto::backups::symmetric::{
    ALGORITHM, SECRET_NAME, SymmetricBackupError, SymmetricBackupKey,
};
use ruma::{
    OwnedRoomId,
    api::{
        client::backup::{
            RoomKeyBackup, add_backup_keys, create_backup_version, delete_backup_version,
            get_backup_keys, get_latest_backup_info,
        },
        error::ErrorKind,
    },
    serde::Raw,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tracing::{info, warn};
use zeroize::{Zeroize, Zeroizing};

use super::secret_storage::{SecretStorageError, SecretStore};
use crate::Client;

const STATE_KEY: &[u8] = b"io.github.orion2809.symmetric_backup";
const BATCH: usize = 100;

/// Something went wrong with the backup.
#[derive(Debug, Error)]
pub enum BackupError {
    /// This device has no backup key yet.
    #[error("the backup isn't set up on this device")]
    NotEnabled,
    /// The backup on the server was made with another key.
    #[error("the backup on the server was made with another key")]
    OtherKey,
    /// The server changed the backup while it was in use.
    #[error("the backup on the server was replaced")]
    Replaced,
    /// The key or an entry isn't valid.
    #[error(transparent)]
    Crypto(#[from] SymmetricBackupError),
    /// Secret storage couldn't be used.
    #[error(transparent)]
    SecretStorage(#[from] SecretStorageError),
    /// The rest of the SDK reported a problem.
    #[error(transparent)]
    Sdk(#[from] crate::Error),
}

type Result<T, E = BackupError> = std::result::Result<T, E>;

macro_rules! sdk_error {
    ($($source:ty),*) => {$(
        impl From<$source> for BackupError {
            fn from(error: $source) -> Self {
                Self::Sdk(error.into())
            }
        }
    )*};
}
sdk_error!(
    crate::HttpError,
    matrix_sdk_base::StoreError,
    matrix_sdk_base::crypto::CryptoStoreError,
    serde_json::Error
);

#[derive(Serialize, Deserialize)]
struct State {
    key: String,
    version: String,
}

impl Drop for State {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// What the server holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerBackup {
    /// The version, as the server names it.
    pub version: String,
    /// How many room keys it holds.
    pub count: u64,
    description: Value,
}

impl ServerBackup {
    fn fits(&self, key: &SymmetricBackupKey) -> bool {
        self.description.get("algorithm").and_then(Value::as_str) == Some(ALGORITHM)
            && self.description.get("auth_data").is_some_and(|data| key.matches(data))
    }
}

/// The room key backup that is safe against quantum computers. Get it with
/// [`Encryption::symmetric_backup`][super::Encryption::symmetric_backup].
#[derive(Clone, Debug)]
pub struct SymmetricBackup {
    client: Client,
}

impl SymmetricBackup {
    pub(super) fn new(client: Client) -> Self {
        Self { client }
    }

    /// Is the backup set up on this device?
    pub async fn is_enabled(&self) -> Result<bool> {
        Ok(self.state().await?.is_some())
    }

    /// The backup key of this device, if the backup is set up.
    pub async fn key(&self) -> Result<Option<SymmetricBackupKey>> {
        Ok(match self.state().await? {
            Some(state) => Some(SymmetricBackupKey::from_base64(&state.key)?),
            None => None,
        })
    }

    /// Set the backup up with a new key, or go on with the one in use.
    pub async fn enable(&self) -> Result<SymmetricBackupKey> {
        let key = match self.key().await? {
            Some(key) => key,
            None => SymmetricBackupKey::new(),
        };
        match self.server_backup().await? {
            Some(backup) if backup.fits(&key) => self.use_version(&key, backup.version).await?,
            _ => self.create_version(&key).await?,
        }
        Ok(key)
    }

    /// Set the backup up with a key that another device made.
    ///
    /// If the server holds no backup any more, this makes a new one with the
    /// same key. If it holds one with another key, that is an error, and
    /// nothing changes.
    pub async fn enable_with_key(&self, key: &SymmetricBackupKey) -> Result<()> {
        match self.server_backup().await? {
            Some(backup) if backup.fits(key) => self.use_version(key, backup.version).await,
            Some(_) => Err(BackupError::OtherKey),
            None => self.create_version(key).await,
        }
    }

    /// Keep the backup key in secret storage, for the user's next device.
    pub async fn save_key_to(&self, store: &SecretStore) -> Result<()> {
        let key = self.key().await?.ok_or(BackupError::NotEnabled)?;
        Ok(store.put_secret(SECRET_NAME, &key.to_base64()).await?)
    }

    /// Read the backup key from secret storage and set the backup up with it.
    /// Returns whether secret storage had a key.
    pub async fn enable_from(&self, store: &SecretStore) -> Result<bool> {
        let Some(key) = store.get_secret(SECRET_NAME).await?.map(Zeroizing::new) else {
            return Ok(false);
        };
        self.enable_with_key(&SymmetricBackupKey::from_base64(&key)?).await?;
        Ok(true)
    }

    /// Encrypt and upload every room key that isn't in the backup yet.
    /// Returns how many there were.
    pub async fn upload(&self) -> Result<usize> {
        let state = self.state().await?.ok_or(BackupError::NotEnabled)?;
        let key = SymmetricBackupKey::from_base64(&state.key)?;
        let version = state.version.clone();
        let mut uploaded = 0;

        loop {
            let sessions = {
                let olm = self.client.olm_machine().await;
                let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
                olm.store().inbound_group_sessions_for_backup(&version, BATCH).await?
            };
            if sessions.is_empty() {
                return Ok(uploaded);
            }

            let mut rooms: BTreeMap<OwnedRoomId, RoomKeyBackup> = BTreeMap::new();
            for session in &sessions {
                rooms
                    .entry(session.room_id().to_owned())
                    .or_insert_with(|| RoomKeyBackup::new(BTreeMap::new()))
                    .sessions
                    .insert(
                        session.session_id().to_owned(),
                        Raw::new(&key.seal(session).await)?.cast_unchecked(),
                    );
            }

            let request = add_backup_keys::v3::Request::new(version.clone(), rooms);
            if let Err(error) = self.client.send(request).await {
                return Err(match error.client_api_error_kind() {
                    Some(ErrorKind::WrongRoomKeysVersion { .. } | ErrorKind::NotFound) => {
                        BackupError::Replaced
                    }
                    _ => error.into(),
                });
            }

            let ids: Vec<_> = sessions.iter().map(|s| (s.room_id(), s.session_id())).collect();
            let olm = self.client.olm_machine().await;
            let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
            olm.store().mark_inbound_group_sessions_as_backed_up(&version, &ids).await?;
            uploaded += ids.len();
        }
    }

    /// Download the backup and import every room key that is better than what
    /// this device has. Returns how many were imported.
    ///
    /// Entries that don't open are left out: they weren't written by one of
    /// the user's devices.
    pub async fn restore(&self) -> Result<usize> {
        let state = self.state().await?.ok_or(BackupError::NotEnabled)?;
        let key = SymmetricBackupKey::from_base64(&state.key)?;
        let version = state.version.clone();
        let backup = self.client.send(get_backup_keys::v3::Request::new(version.clone())).await?;

        let mut sessions = Vec::new();
        for (room_id, room) in &backup.rooms {
            for (session_id, entry) in &room.sessions {
                match entry
                    .deserialize_as_unchecked::<Value>()
                    .map_err(|_| SymmetricBackupError::Malformed)
                    .and_then(|entry| key.open(room_id, session_id, &entry))
                {
                    Ok(session) => sessions.push(session),
                    Err(error) => warn!(?room_id, session_id, "Left out a room key: {error}"),
                }
            }
        }

        let olm = self.client.olm_machine().await;
        let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
        let result = olm.store().import_from_symmetric_backup(sessions, &version).await?;
        info!(imported = result.imported_count, total = result.total_count, "Backup restored");
        Ok(result.imported_count)
    }

    /// Delete the backup from the server and forget its key.
    pub async fn delete(&self) -> Result<()> {
        if let Some(state) = self.state().await? {
            let request = delete_backup_version::v3::Request::new(state.version.clone());
            match self.client.send(request).await {
                Err(error) if !is_not_found(&error) => return Err(error.into()),
                _ => (),
            }
        }
        self.client.state_store().remove_custom_value(STATE_KEY).await?;
        Ok(())
    }

    /// What the server says it holds now.
    pub async fn server_backup(&self) -> Result<Option<ServerBackup>> {
        match self.client.send(get_latest_backup_info::v3::Request::new()).await {
            Ok(info) => Ok(Some(ServerBackup {
                version: info.version,
                count: info.count.into(),
                description: info.algorithm.deserialize_as_unchecked()?,
            })),
            Err(error) if is_not_found(&error) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn create_version(&self, key: &SymmetricBackupKey) -> Result<()> {
        let description =
            Raw::new(&json!({ "algorithm": ALGORITHM, "auth_data": key.auth_data() }))?;
        let request = create_backup_version::v3::Request::new(description.cast_unchecked());
        let version = self.client.send(request).await?.version;
        self.use_version(key, version).await
    }

    async fn use_version(&self, key: &SymmetricBackupKey, version: String) -> Result<()> {
        if self.state().await?.is_none_or(|state| state.version != version) {
            let olm = self.client.olm_machine().await;
            let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
            olm.store().reset_backup_state().await?;
        }
        let state = Zeroizing::new(serde_json::to_vec(&State { key: key.to_base64().to_string(), version })?);
        self.client.state_store().set_custom_value(STATE_KEY, state.to_vec()).await?;
        Ok(())
    }

    async fn state(&self) -> Result<Option<State>> {
        let value = self.client.state_store().get_custom_value(STATE_KEY).await?;
        Ok(value.map(|value| serde_json::from_slice(&Zeroizing::new(value))).transpose()?)
    }
}

fn is_not_found(error: &crate::HttpError) -> bool {
    matches!(error.client_api_error_kind(), Some(ErrorKind::NotFound))
}
