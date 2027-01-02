//! A room key backup on the server that a quantum computer can't open.
//!
//! See [`matrix_sdk_base::crypto::backups::symmetric`] for how a room key is
//! encrypted. This module moves those room keys to and from the server, with
//! the key backup API that every Matrix server has.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use matrix_sdk_base::crypto::backups::symmetric::{
    ALGORITHM, SECRET_NAME, SymmetricBackupError, SymmetricBackupKey,
};
use ruma::{
    MilliSecondsSinceUnixEpoch, OwnedRoomId, RoomId, UInt,
    api::{
        client::backup::{
            RoomKeyBackup, add_backup_keys, create_backup_version, delete_backup_keys_for_room,
            delete_backup_keys_for_session, delete_backup_version, get_backup_keys,
            get_backup_keys_for_session, get_latest_backup_info,
        },
        error::ErrorKind,
    },
    serde::{Base64, Raw, base64::Standard},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::{info, warn};
use zeroize::{Zeroize, Zeroizing};

use super::secret_storage::{SecretStorageError, SecretStore};
use crate::Client;

const BEGUN_KEY: &[u8] = b"symmetric_backup.begun";
const STATE_KEY: &[u8] = b"io.github.orion2809.symmetric_backup";
const LEFT_KEY: &[u8] = b"io.github.orion2809.symmetric_backup_left";
/// Names of the keys that count no more, and that were in use here.
const OVER_KEY: &[u8] = b"io.github.orion2809.symmetric_backup_over";
/// The same, as other devices of this user said. One of them may turn out to be
/// somebody else's, so they push nothing out of the list above.
/// They stand by who said so, because one of these devices can be a thief's.
const HEARD_OVER_KEY: &[u8] = b"io.github.orion2809.symmetric_backup_over_heard";
/// By the name of a key: the devices that have it, see
/// [`SymmetricBackup::note_who_has`].
const WHO_HAS_KEY: &[u8] = b"io.github.orion2809.symmetric_backup_who_has";
/// Names of the keys that somebody else knows, see
/// [`SymmetricBackup::distrust`]. This stands by itself, so nothing that
/// happens to the backup meanwhile loses it.
const DISTRUSTED_KEY: &[u8] = b"io.github.orion2809.symmetric_backup_distrusted";
/// More than anybody makes.
const MOST_NAMES: usize = 200;
/// Of the keys in the list of who has them.
const MOST_KEYS: usize = 20;
/// Of the devices that have one key.
const MOST_DEVICES: usize = 1000;
const BATCH: usize = 100;
/// In front of a room's ID: its keys that were forgotten on purpose, see
/// [`SymmetricBackup::note_forgotten`].
const FORGOTTEN_KEY: &str = "io.github.orion2809.symmetric_backup_forgotten.";
/// Of one room. The newest stay.
const MOST_FORGOTTEN: usize = 10_000;

/// Enough to tell the keys of one room apart, and short.
fn mark_of(session_id: &str) -> String {
    let hash = Sha256::new().chain_update(FORGOTTEN_KEY).chain_update(session_id).finalize();
    Base64::<Standard, _>::new(hash[..12].to_vec()).encode()
}

/// Says nothing about the key itself.
fn name_of(key: &str) -> String {
    let hash = Sha256::new().chain_update(OVER_KEY).chain_update(b"/").chain_update(key).finalize();
    Base64::<Standard, _>::new(hash.to_vec()).encode()
}

/// What [`WHO_HAS_KEY`] holds, the newest key last.
type WhoHas = Vec<(String, BTreeSet<String>)>;

/// Whether it can be a name from [`name_of`]. Another device can say anything.
fn is_name(name: &str) -> bool {
    name.len() == 43 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

/// With these too, and never more than fit. The newest stay.
fn with_names(mut all: Vec<String>, more: Vec<String>) -> Vec<String> {
    let more = more.into_iter().filter(|name| is_name(name));
    for name in more.take(MOST_NAMES) {
        if !all.contains(&name) {
            all.push(name);
        }
    }
    all.drain(..all.len().saturating_sub(MOST_NAMES));
    all
}

/// For each time that what is saved here is read, changed and saved again.
static TURN: Mutex<()> = Mutex::const_new(());

/// Something went wrong with the backup.
#[derive(Debug, Error)]
pub enum BackupError {
    /// This device has no backup key yet.
    #[error("the backup isn't set up on this device")]
    NotEnabled,
    /// The backup on the server was made with another key.
    #[error("the backup on the server was made with another key")]
    OtherKey,
    /// This key was given up for a newer one, and somebody else may know it.
    #[error("that key of the backup counts no more")]
    GivenUp,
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

impl BackupError {
    /// The server says that it has no such backup any more.
    pub fn is_deleted(&self) -> bool {
        matches!(self, Self::Sdk(crate::Error::Http(error)) if is_not_found(error))
    }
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
    /// The key that takes over, while [`SymmetricBackup::renew`] is under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    /// Versions with older keys. They go once this one holds everything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    old: Vec<String>,
    /// The name of the key that this one took the place of. It's saved together
    /// with the new one, or a device that is closed in between would go on to
    /// take the old key for a good one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gives_up: Option<String>,
    /// Another device made a newer version, and this one lacks its key.
    #[serde(default)]
    replaced: bool,
    /// From before that was kept under [`DISTRUSTED_KEY`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    distrusted: bool,
    /// Whether this device made the key, and didn't get it from somewhere.
    #[serde(default)]
    made_here: bool,
    /// Whether each key in this version says who sent it, if this device knew.
    #[serde(default)]
    with_senders: bool,
}

impl Drop for State {
    fn drop(&mut self) {
        self.key.zeroize();
        self.next.zeroize();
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
        Ok(self.state().await?.is_some_and(|state| !state.replaced))
    }

    /// The backup key of this device, if the backup is set up.
    pub async fn key(&self) -> Result<Option<SymmetricBackupKey>> {
        Ok(match self.state().await? {
            Some(state) => Some(SymmetricBackupKey::from_base64(&state.key)?),
            None => None,
        })
    }

    /// The version that this device uses, as the server names it.
    pub async fn version(&self) -> Result<Option<String>> {
        Ok(self.state().await?.filter(|state| !state.replaced).map(|state| state.version.clone()))
    }

    /// Set the backup up with a new key, or go on with the one in use.
    pub async fn enable(&self) -> Result<SymmetricBackupKey> {
        let (key, is_new) = match self.key().await? {
            Some(key) => (key, false),
            None => (self.begun_key().await?, true),
        };
        match self.server_backup().await? {
            // Only the answer got lost the last time.
            Some(backup) if is_new && backup.fits(&key) => {
                self.start_version(&key, backup.version, Vec::new(), true).await?;
            }
            Some(backup) if backup.fits(&key) => self.use_version(&key, backup.version).await?,
            _ => {
                let version = self.new_version(&key).await?;
                if is_new {
                    self.start_version(&key, version, Vec::new(), true).await?;
                } else {
                    self.use_version(&key, version).await?;
                }
            }
        }
        Ok(key)
    }

    /// The key of a backup that is being made. It's noted before the server
    /// hears of it: if only the answer got lost, nobody could open that backup.
    async fn begun_key(&self) -> Result<SymmetricBackupKey> {
        if let Some(key) = self.noted_key().await?
            && !self.is_over(&key).await?
        {
            return Ok(key);
        }
        let key = SymmetricBackupKey::new();
        let noted = Zeroizing::new(key.to_base64().as_bytes().to_vec());
        self.client.state_store().set_custom_value(BEGUN_KEY, noted.to_vec()).await?;
        Ok(key)
    }

    async fn noted_key(&self) -> Result<Option<SymmetricBackupKey>> {
        let noted = self.client.state_store().get_custom_value(BEGUN_KEY).await?;
        let noted = noted.map(Zeroizing::new);
        let noted = noted.as_ref().and_then(|noted| std::str::from_utf8(noted).ok());
        Ok(noted.and_then(|noted| SymmetricBackupKey::from_base64(noted).ok()))
    }

    /// Whether the backup that the server holds is the one that this device was
    /// just making, and only the answer got lost.
    pub async fn was_just_begun(&self) -> Result<bool> {
        let Some(key) = self.noted_key().await? else { return Ok(false) };
        Ok(self.server_backup().await?.is_some_and(|backup| backup.fits(&key)))
    }

    /// Set the backup up with a key that another device made.
    ///
    /// If the server holds no backup any more, this makes a new one with the
    /// same key. If it holds one with another key, that is an error, and
    /// nothing changes.
    pub async fn enable_with_key(&self, key: &SymmetricBackupKey) -> Result<()> {
        if self.is_over(key).await? {
            return Err(BackupError::GivenUp);
        }
        match self.server_backup().await? {
            Some(backup) if backup.fits(key) => self.use_version(key, backup.version).await,
            Some(_) => Err(BackupError::OtherKey),
            None => self.create_version(key).await,
        }
    }

    /// Go over to the backup that another device made with this key, if that is
    /// the one that the server holds. Nothing is made anew here.
    pub async fn go_over_to(&self, key: &SymmetricBackupKey) -> Result<()> {
        if self.is_over(key).await? {
            return Err(BackupError::GivenUp);
        }
        match self.server_backup().await? {
            Some(backup) if backup.fits(key) => self.use_version(key, backup.version).await,
            Some(_) => Err(BackupError::OtherKey),
            None => Err(BackupError::NotEnabled),
        }
    }

    /// Whether the server still has the backup that this device uses. If it's
    /// gone, or another one took its place, nothing more goes there. Uploading
    /// finds that out as well, but only once there's something new.
    pub async fn is_still_there(&self) -> Result<bool> {
        let Some(state) = self.state().await?.filter(|state| !state.replaced) else {
            return Ok(false);
        };
        let there = self.server_backup().await?.is_some_and(|there| there.version == state.version);
        if !there {
            self.change(&state, |state| state.replaced = true).await?;
        }
        Ok(there)
    }

    /// Put a backup with the key of this device on the server again, if it has
    /// none any more. Returns whether it did.
    ///
    /// Never in the place of another one: that can be from a device of this user
    /// that made a newer key, and hasn't said so yet.
    pub async fn make_again(&self) -> Result<bool> {
        let Some(state) = self.state().await?.filter(|state| state.replaced) else {
            return Ok(false);
        };
        let key = SymmetricBackupKey::from_base64(&state.key)?;
        if self.is_over(&key).await?
            || !self.is_trusted(&state).await?
            || self.server_backup().await?.is_some()
        {
            return Ok(false);
        }
        self.create_version(&key).await?;
        Ok(true)
    }

    /// Whether this device made the key that it uses. One that only has it from
    /// somewhere can't know whether it's still the one that counts.
    pub async fn was_made_here(&self) -> Result<bool> {
        Ok(self.state().await?.is_some_and(|state| state.made_here))
    }

    /// The names of the keys that this user gave up, as far as this device
    /// knows. A server can hand out an old description of the backup, and an old
    /// message with its key, at any time. So the order counts, and not the
    /// server's word.
    pub async fn given_up(&self) -> Result<Vec<String>> {
        let mut all = self.given_up_here().await?;
        all.extend(self.heard_over().await?.into_values().flatten());
        Ok(all)
    }

    /// The same for another device, which takes no more than this many. The last
    /// ones count most there. Those that are known here from itself come last, and
    /// of the others as many from each device: one of them may have said a lot.
    pub async fn given_up_to_tell(&self) -> Result<Vec<String>> {
        let mut all = self.given_up_here().await?;
        all.reverse();
        let mut heard: Vec<_> =
            self.heard_over().await?.into_values().map(|names| names.into_iter().rev()).collect();
        while all.len() < MOST_NAMES {
            let round: Vec<_> = heard.iter_mut().filter_map(Iterator::next).collect();
            if round.is_empty() {
                break;
            }
            for name in round {
                if !all.contains(&name) {
                    all.push(name);
                }
            }
        }
        all.truncate(MOST_NAMES);
        all.reverse();
        Ok(all)
    }

    async fn given_up_here(&self) -> Result<Vec<String>> {
        let mut all = self.names(OVER_KEY).await?;
        let last = self.state().await?.and_then(|state| state.gives_up.clone());
        all.extend(last.filter(|name| !all.contains(name)));
        Ok(all)
    }

    async fn heard_over(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let value = self.client.state_store().get_custom_value(HEARD_OVER_KEY).await?;
        Ok(value.map(|value| serde_json::from_slice(&value)).transpose()?.unwrap_or_default())
    }

    /// Whether this key was given up.
    pub async fn is_over(&self, key: &SymmetricBackupKey) -> Result<bool> {
        Ok(self.given_up().await?.contains(&name_of(&key.to_base64())))
    }

    /// Another device of this user, `by`, says that these keys were given up. If
    /// the one in use here is among them, nothing more is closed with it.
    pub async fn note_given_up(&self, by: &str, names: Vec<String>) -> Result<()> {
        {
            let _turn = TURN.lock().await;
            let mut heard = self.heard_over().await?;
            let before = heard.get(by).cloned().unwrap_or_default();
            let all = with_names(before.clone(), names);
            if all != before {
                heard.insert(by.to_owned(), all);
                let store = self.client.state_store();
                store.set_custom_value(HEARD_OVER_KEY, serde_json::to_vec(&heard)?).await?;
            }
        }
        self.stop_if_over().await
    }

    /// This device doesn't use that key any more.
    async fn give_up(&self, key: &str) -> Result<()> {
        self.add_names(OVER_KEY, vec![name_of(key)]).await?;
        self.stop_if_over().await
    }

    async fn stop_if_over(&self) -> Result<()> {
        let over = self.given_up().await?;
        let _turn = TURN.lock().await;
        if let Some(mut state) = self.state().await?
            && !state.replaced
            && over.contains(&name_of(&state.key))
        {
            state.replaced = true;
            self.save(&state).await?;
        }
        Ok(())
    }

    async fn names(&self, kept_at: &[u8]) -> Result<Vec<String>> {
        let value = self.client.state_store().get_custom_value(kept_at).await?;
        Ok(value.map(|value| serde_json::from_slice(&value)).transpose()?.unwrap_or_default())
    }

    async fn add_names(&self, kept_at: &[u8], names: Vec<String>) -> Result<()> {
        let _turn = TURN.lock().await;
        let before = self.names(kept_at).await?;
        let mut all = with_names(before.clone(), names);
        if all == before {
            return Ok(());
        }
        // Other devices can name many. The one that's in use here stays among them.
        if let Some(state) = self.state().await? {
            let in_use = name_of(&state.key);
            if before.contains(&in_use) && !all.contains(&in_use) {
                all[0] = in_use;
            }
        }
        let store = self.client.state_store();
        store.set_custom_value(kept_at, serde_json::to_vec(&all)?).await?;
        Ok(())
    }

    /// Whether nothing that is in this backup counts any more, until there's a
    /// new key. A device that was removed knows this one, and can have put room
    /// keys there that say whatever they like about who sent them. What this
    /// device has itself still goes there.
    ///
    /// Another device doesn't know whether the user has made a new key since, so
    /// it hears the name of the one that is meant, see
    /// [`Self::distrusted_key`].
    pub async fn distrust(&self, on: bool) -> Result<()> {
        let Some(state) = self.state().await? else { return Ok(()) };
        let name = name_of(&state.key);
        if on {
            return self.distrust_key(&name).await;
        }
        let _turn = TURN.lock().await;
        let mut all = self.names(DISTRUSTED_KEY).await?;
        if all.contains(&name) {
            all.retain(|one| *one != name);
            let store = self.client.state_store();
            store.set_custom_value(DISTRUSTED_KEY, serde_json::to_vec(&all)?).await?;
        }
        if let Some(mut state) = self.state().await?
            && state.distrusted
        {
            state.distrusted = false;
            self.save(&state).await?;
        }
        Ok(())
    }

    /// The name of the key in use here, if [`Self::distrust`] was said of it.
    pub async fn distrusted_key(&self) -> Result<Option<String>> {
        let Some(state) = self.state().await? else { return Ok(None) };
        let is_distrusted = !self.is_trusted(&state).await?;
        Ok(is_distrusted.then(|| name_of(&state.key)))
    }

    /// Another device says this of the key with that name. This one may get that
    /// key only later.
    pub async fn distrust_key(&self, name: &str) -> Result<()> {
        self.add_names(DISTRUSTED_KEY, vec![name.to_owned()]).await
    }

    /// What a key is called in all of these.
    pub fn name(key: &SymmetricBackupKey) -> String {
        name_of(&key.to_base64())
    }

    /// These devices of the user have the key with that name: they got it from
    /// here, or whoever gave it to this one says so.
    ///
    /// A device can be removed by one that hasn't heard of the newest key. That
    /// one says nothing about it then, so each has to know it by itself.
    pub async fn note_who_has(
        &self,
        name: &str,
        devices: impl IntoIterator<Item = String>,
    ) -> Result<()> {
        self.note_who_has_it(name, devices, usize::MAX).await
    }

    /// The same, if only another device says so. It can name as many as it likes,
    /// and they don't keep out those that this one knows of by itself.
    pub async fn hear_who_has(
        &self,
        name: &str,
        devices: impl IntoIterator<Item = String>,
    ) -> Result<()> {
        self.note_who_has_it(name, devices, MOST_DEVICES).await
    }

    async fn note_who_has_it(
        &self,
        name: &str,
        devices: impl IntoIterator<Item = String>,
        most: usize,
    ) -> Result<()> {
        if !is_name(name) {
            return Ok(());
        }
        let _turn = TURN.lock().await;
        let in_use = self.state().await?.map(|state| name_of(&state.key));
        let mut all = self.all_who_have().await?;
        let mut these = match all.iter().position(|(one, _)| one == name) {
            Some(at) => all.remove(at).1,
            None => BTreeSet::new(),
        };
        for device in devices.into_iter().filter(|device| device.len() <= 255) {
            if these.len() < most {
                these.insert(device);
            }
        }
        all.push((name.to_owned(), these));
        while all.len() > MOST_KEYS {
            let oldest = all.iter().position(|(one, _)| Some(one) != in_use.as_ref());
            all.remove(oldest.unwrap_or_default());
        }
        let store = self.client.state_store();
        store.set_custom_value(WHO_HAS_KEY, serde_json::to_vec(&all)?).await?;
        Ok(())
    }

    async fn all_who_have(&self) -> Result<WhoHas> {
        let value = self.client.state_store().get_custom_value(WHO_HAS_KEY).await?;
        Ok(value.map(|value| serde_json::from_slice(&value)).transpose()?.unwrap_or_default())
    }

    /// The devices that have the key with that name, as far as this one knows.
    pub async fn who_has(&self, name: &str) -> Result<BTreeSet<String>> {
        let all = self.all_who_have().await?;
        Ok(all.into_iter().find(|(one, _)| one == name).map(|(_, these)| these).unwrap_or_default())
    }

    /// These devices were removed. [`Self::distrust`] every key that one of them
    /// has, also one that isn't in use here yet.
    pub async fn distrust_what_they_have(&self, out: &BTreeSet<String>) -> Result<()> {
        let all = self.all_who_have().await?;
        let theirs = all.into_iter().filter(|(_, these)| !these.is_disjoint(out));
        self.add_names(DISTRUSTED_KEY, theirs.map(|(name, _)| name).collect()).await
    }

    /// What came from a backup whose key one of these devices has, and only after
    /// that one was removed, says nothing any more about who sent it. `out` is
    /// when they were removed, in milliseconds since 1970 and by the clock of
    /// this device.
    ///
    /// Another device of the user can know of it long before this one, which has
    /// taken everything from there by then.
    pub async fn doubt_what_they_wrote(&self, out: &BTreeMap<String, u64>) -> Result<usize> {
        let distrusted = self.names(DISTRUSTED_KEY).await?;
        let mut doubted = 0;
        for (name, devices) in self.all_who_have().await? {
            let since = devices.iter().filter_map(|device| out.get(device)).min();
            let Some(since) = since.filter(|_| distrusted.contains(&name)) else { continue };
            let since = (*since).try_into().unwrap_or(UInt::MAX);
            let olm = self.client.olm_machine().await;
            let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
            let since = MilliSecondsSinceUnixEpoch(since);
            doubted += olm.store().doubt_senders_from_backup(&name, since).await?;
        }
        Ok(doubted)
    }

    async fn is_trusted(&self, state: &State) -> Result<bool> {
        let names = self.names(DISTRUSTED_KEY).await?;
        Ok(!state.distrusted && !names.contains(&name_of(&state.key)))
    }

    /// Whether what the server gave out for this version may still be used. It
    /// can take its time with the answer, and somebody's device may have been
    /// removed meanwhile.
    async fn still_counts(&self, asked: &State) -> Result<bool> {
        let Some(now) = self.state().await? else { return Ok(false) };
        Ok(now.key == asked.key && self.is_trusted(&now).await?)
    }

    /// Get ready for [`SymmetricBackup::renew`]: choose the next key. Nothing on
    /// the server changes yet. What only the server holds has to be fetched
    /// before, see [`SymmetricBackup::restore_before_it_goes`].
    pub async fn prepare_renewal(&self) -> Result<()> {
        let _turn = TURN.lock().await;
        let Some(mut state) = self.state().await? else { return Ok(()) };
        if state.next.is_some() {
            return Ok(());
        }
        state.next = Some(SymmetricBackupKey::new().to_base64().to_string());
        self.save(&state).await
    }

    /// Go on with a new key and a new version, and keep the key in this new
    /// secret storage. Whoever has the old key can't open what comes after.
    ///
    /// The next [`SymmetricBackup::upload`] fills the new version and then
    /// deletes the old one. If this stops half way, calling it again goes on
    /// from there.
    pub async fn renew(&self, store: &SecretStore) -> Result<()> {
        self.prepare_renewal().await?;
        let Some(state) = self.state().await? else {
            self.enable().await?;
            return self.save_key_to(store).await;
        };
        let next = state.next.as_ref().ok_or(BackupError::NotEnabled)?;
        store.put_secret(SECRET_NAME, next).await?;

        let key = SymmetricBackupKey::from_base64(next)?;
        let version = match self.server_backup().await? {
            // Made before it stopped half way.
            Some(backup) if backup.fits(&key) => backup.version,
            _ => self.new_version(&key).await?,
        };
        let mut old = state.old.clone();
        old.push(state.version.clone());
        self.start_version(&key, version, old, true).await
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
        let mut state = self.state().await?.ok_or(BackupError::NotEnabled)?;
        let key = SymmetricBackupKey::from_base64(&state.key)?;
        if self.is_over(&key).await? {
            return Err(BackupError::Replaced);
        }
        let version = state.version.clone();
        let mut uploaded = 0;

        if !state.with_senders {
            // From an app that uploaded a key as soon as it came, and never again.
            let olm = self.client.olm_machine().await;
            olm.as_ref().ok_or(crate::Error::NoOlmMachine)?.store().reset_backup_state().await?;
            state = self.change(&state, |state| state.with_senders = true).await?;
        }

        loop {
            let sessions = {
                let olm = self.client.olm_machine().await;
                let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
                olm.store().inbound_group_sessions_for_backup(&version, BATCH).await?
            };
            if sessions.is_empty() {
                if !state.old.is_empty() {
                    self.delete_old(state).await?;
                }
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
                        self.change(&state, |state| state.replaced = true).await?;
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

            // What was found out about the sender while the key was on its way.
            olm.store().back_up_again_with_sender(&sessions).await?;
        }
    }

    /// Download the backup and import every room key that is better than what
    /// this device has. Returns how many were imported.
    ///
    /// Entries that don't open are left out: they weren't written by one of
    /// the user's devices.
    pub async fn restore(&self) -> Result<usize> {
        let state = self.state().await?.ok_or(BackupError::NotEnabled)?;
        if !self.is_trusted(&state).await? {
            return Ok(0);
        }
        Ok(self.restore_from(state, true, false).await?.0)
    }

    /// The last time that this backup is needed, because it's about to go. If
    /// somebody else could write to it, what isn't here yet comes all the same,
    /// and none of it says who sent it. If there's none, nothing is missing.
    pub async fn restore_before_it_goes(&self) -> Result<usize> {
        match self.restore_whatever_it_is().await.map(|(imported, _)| imported) {
            // Another device may have deleted that version.
            Err(error) if error.is_deleted() => Ok(0),
            restored => restored,
        }
    }

    /// Like [`Self::restore()`], also if somebody else could write to it.
    /// Nothing that comes from it says who sent it then.
    ///
    /// Returns how many were new here, and how many the server had in its answer.
    pub async fn restore_whatever_it_is(&self) -> Result<(usize, usize)> {
        let Some(state) = self.state().await? else { return Ok((0, 0)) };
        let is_trusted = self.is_trusted(&state).await?;
        self.restore_from(state, is_trusted, true).await
    }

    async fn restore_from(
        &self,
        state: State,
        mut is_trusted: bool,
        it_goes: bool,
    ) -> Result<(usize, usize)> {
        let key = SymmetricBackupKey::from_base64(&state.key)?;
        let version = state.version.clone();
        // All of it comes as one answer, and that takes long on a slow line.
        let config = self.client.request_config().timeout(Duration::from_secs(10 * 60));
        let backup = self
            .client
            .send(get_backup_keys::v3::Request::new(version.clone()))
            .with_request_config(config)
            .await?;

        let mut sessions = Vec::new();
        for (room_id, room) in &backup.rooms {
            let forgotten = self.forgotten(room_id).await?;
            for (session_id, entry) in &room.sessions {
                match entry
                    .deserialize_as_unchecked::<Value>()
                    .map_err(|_| SymmetricBackupError::Malformed)
                    .and_then(|entry| key.open(room_id, session_id, &entry))
                {
                    // Forgotten on purpose, and the server kept it.
                    Ok(_) if forgotten.contains(&mark_of(session_id)) => (),
                    Ok(session) => sessions.push(session),
                    Err(error) => warn!(?room_id, session_id, "Left out a room key: {error}"),
                }
            }
        }

        if is_trusted && !self.still_counts(&state).await? {
            if !it_goes {
                return Ok((0, 0));
            }
            is_trusted = false;
        }
        let olm = self.client.olm_machine().await;
        let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
        let name = name_of(&state.key);
        let result = if is_trusted {
            let result = olm.store().import_from_symmetric_backup(sessions, &version, &name).await?;
            self.look_once_more(&state, &name).await?;
            result
        } else {
            olm.store().import_from_doubted_backup(sessions, &version, &name).await?
        };
        info!(imported = result.imported_count, total = result.total_count, "Backup restored");
        let there = backup.rooms.values().map(|room| room.sessions.len()).sum();
        Ok((result.imported_count, there))
    }

    /// It takes a while until all that came from there is saved. Whoever found out meanwhile that somebody else could
    /// write to it looked only at what was here.
    async fn look_once_more(&self, state: &State, name: &str) -> Result<()> {
        let olm = self.client.olm_machine().await;
        let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
        // Whoever finds that out notes it first and looks then. So if it isn't noted by now, all of this is looked at.
        // Not if only a newer backup has taken its place.
        if !self.is_trusted(state).await?
            && let Some(since) = olm.store().doubted_backup_since(name).await?
        {
            olm.store().doubt_senders_from_backup(name, since).await?;
        }
        Ok(())
    }

    /// Look for one room key that this device doesn't have, or only a later part
    /// of. Another device can upload it at any time after [`Self::restore()`].
    /// Returns whether there was something new.
    ///
    /// As in [`Self::restore_whatever_it_is()`], if somebody else could write to
    /// the backup, it doesn't say who sent it.
    pub async fn restore_one(&self, room_id: &RoomId, session_id: &str) -> Result<bool> {
        if self.forgotten(room_id).await?.contains(&mark_of(session_id)) {
            return Ok(false);
        }
        let state = self.state().await?.ok_or(BackupError::NotEnabled)?;
        let was_trusted = self.is_trusted(&state).await?;
        let key = SymmetricBackupKey::from_base64(&state.key)?;
        let request = get_backup_keys_for_session::v3::Request::new(
            state.version.clone(),
            room_id.to_owned(),
            session_id.to_owned(),
        );
        let entry = match self.client.send(request).await {
            Ok(answer) => answer.key_data,
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let entry = entry
            .deserialize_as_unchecked::<Value>()
            .map_err(|_| SymmetricBackupError::Malformed)?;
        let session = key.open(room_id, session_id, &entry)?;

        let is_trusted = was_trusted && self.still_counts(&state).await?;
        let (version, name) = (&state.version, name_of(&state.key));
        let olm = self.client.olm_machine().await;
        let store = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?.store();
        let result = if is_trusted {
            let result =
                store.import_from_symmetric_backup(vec![session], version, &name).await?;
            self.look_once_more(&state, &name).await?;
            result
        } else {
            store.import_from_doubted_backup(vec![session], version, &name).await?
        };
        Ok(result.imported_count > 0)
    }

    /// Forget the backup's key and delete the backup from the server.
    ///
    /// The key goes first, whatever the server answers. Somebody else may know
    /// it, and nothing more may be closed with it then. If this stops half way,
    /// calling it again, or making a new backup, goes on from there.
    pub async fn delete(&self) -> Result<()> {
        // Also one that the server never heard of, or didn't confirm.
        if let Some(noted) = self.noted_key().await? {
            self.give_up(&noted.to_base64()).await?;
        }
        self.client.state_store().remove_custom_value(BEGUN_KEY).await?;
        if let Some(state) = self.state().await? {
            let mut left = self.left_versions().await?;
            left.push(state.version.clone());
            left.extend(state.old.iter().cloned());
            self.save_left_versions(&left).await?;
            if let Some(name) = state.gives_up.clone() {
                self.add_names(OVER_KEY, vec![name]).await?;
            }
            self.give_up(&state.key).await?;
            let _turn = TURN.lock().await;
            self.client.state_store().remove_custom_value(STATE_KEY).await?;
        }
        for version in self.versions().await? {
            self.delete_version(version).await?;
        }
        self.save_left_versions(&[]).await
    }

    /// Versions that are to be deleted, and whose key is gone already.
    async fn left_versions(&self) -> Result<Vec<String>> {
        let value = self.client.state_store().get_custom_value(LEFT_KEY).await?;
        Ok(value.map(|value| serde_json::from_slice(&value)).transpose()?.unwrap_or_default())
    }

    async fn save_left_versions(&self, left: &[String]) -> Result<()> {
        let store = self.client.state_store();
        if left.is_empty() {
            store.remove_custom_value(LEFT_KEY).await?;
        } else {
            store.set_custom_value(LEFT_KEY, serde_json::to_vec(left)?).await?;
        }
        Ok(())
    }

    /// Delete the keys of one room from the backup.
    ///
    /// They are what is left on the server of a chat that was deleted.
    pub async fn forget_room(&self, room_id: &RoomId) -> Result<()> {
        for version in self.versions().await? {
            let request =
                delete_backup_keys_for_room::v3::Request::new(version, room_id.to_owned());
            match self.client.send(request).await {
                Err(error) if !is_not_found(&error) => return Err(error.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Delete one key from the backup.
    ///
    /// For one that opens nothing any more, because all of its messages are
    /// deleted.
    pub async fn forget_session(&self, room_id: &RoomId, session_id: &str) -> Result<()> {
        for version in self.versions().await? {
            let request = delete_backup_keys_for_session::v3::Request::new(
                version,
                room_id.to_owned(),
                session_id.to_owned(),
            );
            match self.client.send(request).await {
                Err(error) if !is_not_found(&error) => return Err(error.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// This key stays on this device, and goes from the backup for good. To be
    /// called once the server has deleted the newest message that it opens: no
    /// other device can get one of them any more. Whoever finds the recovery
    /// key later opens less, and a backup doesn't grow for ever.
    pub async fn leave_out(&self, room_id: &RoomId, session_id: &str) -> Result<()> {
        let olm = self.client.olm_machine().await;
        let store = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?.store();
        // First, or the next upload would take it along. None may be under way.
        store.leave_inbound_group_sessions_out_of_backups(&[(room_id, session_id)]).await?;
        self.forget_session(room_id, session_id).await
    }

    /// These keys go from this device for good. The server is asked to take them
    /// out of the backup as well. If it keeps them, and hands the messages out
    /// again, the backup would open what somebody deleted.
    pub(crate) async fn note_forgotten(
        &self,
        room_id: &RoomId,
        sessions: &[String],
    ) -> crate::Result<()> {
        if sessions.is_empty() {
            return Ok(());
        }
        let _turn = TURN.lock().await;
        let mut all = self.forgotten(room_id).await?;
        let known: BTreeSet<_> = all.iter().cloned().collect();
        let marks = sessions.iter().map(|one| mark_of(one));
        let news: BTreeSet<_> = marks.filter(|mark| !known.contains(mark)).collect();
        if news.is_empty() {
            return Ok(());
        }
        all.extend(news);
        all.drain(..all.len().saturating_sub(MOST_FORGOTTEN));
        let place = format!("{FORGOTTEN_KEY}{room_id}");
        let value = serde_json::to_vec(&all)?;
        self.client.state_store().set_custom_value(place.as_bytes(), value).await?;
        Ok(())
    }

    async fn forgotten(&self, room_id: &RoomId) -> crate::Result<Vec<String>> {
        let place = format!("{FORGOTTEN_KEY}{room_id}");
        let value = self.client.state_store().get_custom_value(place.as_bytes()).await?;
        Ok(value.map(|value| serde_json::from_slice(&value)).transpose()?.unwrap_or_default())
    }

    /// All backups of this user that the server can still have.
    async fn versions(&self) -> Result<Vec<String>> {
        let mut versions = self.left_versions().await?;
        if let Some(state) = self.state().await? {
            versions.push(state.version.clone());
            versions.extend(state.old.iter().cloned());
        }
        // Another device can have made a new one meanwhile.
        if let Some(backup) = self.server_backup().await?
            && !versions.contains(&backup.version)
        {
            versions.push(backup.version);
        }
        Ok(versions)
    }

    async fn delete_old(&self, mut state: State) -> Result<()> {
        while let Some(version) = state.old.last().cloned() {
            self.delete_version(version.clone()).await?;
            state = self.change(&state, |state| state.old.retain(|one| *one != version)).await?;
        }
        Ok(())
    }

    async fn delete_version(&self, version: String) -> Result<()> {
        match self.client.send(delete_backup_version::v3::Request::new(version)).await {
            Err(error) if !is_not_found(&error) => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// What the server says it holds now. One that only waits to be deleted
    /// doesn't count.
    pub async fn server_backup(&self) -> Result<Option<ServerBackup>> {
        match self.client.send(get_latest_backup_info::v3::Request::new()).await {
            Ok(info) if self.left_versions().await?.contains(&info.version) => Ok(None),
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
        let version = self.new_version(key).await?;
        self.use_version(key, version).await
    }

    async fn new_version(&self, key: &SymmetricBackupKey) -> Result<String> {
        let description =
            Raw::new(&json!({ "algorithm": ALGORITHM, "auth_data": key.auth_data() }))?;
        let request = create_backup_version::v3::Request::new(description.cast_unchecked());
        Ok(self.client.send(request).await?.version)
    }

    async fn use_version(&self, key: &SymmetricBackupKey, version: String) -> Result<()> {
        match self.state().await? {
            // Already in use, maybe with older versions still to delete. The
            // server can call a version what it likes, so the key counts, too.
            Some(state)
                if state.version == version
                    && !state.replaced
                    && state.key == *key.to_base64() =>
            {
                Ok(())
            }
            // One that was made here can be put on the server again.
            state => {
                let is_same = state.as_ref().is_some_and(|state| state.key == *key.to_base64());
                let made = is_same && state.as_ref().is_some_and(|state| state.made_here);
                // Those from before still have to go, whoever can open them. If another
                // device made this one, it knows only the last of them.
                let mut old = state.as_ref().map(|state| state.old.clone()).unwrap_or_default();
                old.extend(state.filter(|_| is_same).map(|state| state.version.clone()));
                old.retain(|one| *one != version);
                self.start_version(key, version, old, made).await
            }
        }
    }

    async fn start_version(
        &self,
        key: &SymmetricBackupKey,
        version: String,
        mut old: Vec<String>,
        made_here: bool,
    ) -> Result<()> {
        old.extend(self.left_versions().await?.into_iter().filter(|left| *left != version));
        let olm = self.client.olm_machine().await;
        let olm = olm.as_ref().ok_or(crate::Error::NoOlmMachine)?;
        olm.store().reset_backup_state().await?;
        // The one from before that, if this device was closed then.
        if let Some(name) = self.state().await?.and_then(|state| state.gives_up.clone()) {
            self.add_names(OVER_KEY, vec![name]).await?;
        }
        let given = Zeroizing::new(key.to_base64().to_string());
        let before = {
            let _turn = TURN.lock().await;
            // While the server took its time, this device can have gone over to a newer one.
            if self.is_over(key).await? {
                return Err(BackupError::GivenUp);
            }
            let before = self.state().await?;
            let state = State {
                // What was said of the key stands, whatever the server calls the version.
                distrusted: before
                    .as_ref()
                    .is_some_and(|before| before.distrusted && before.key == *given),
                key: given.to_string(),
                version,
                next: None,
                old,
                gives_up: before
                    .as_ref()
                    .filter(|before| before.key != *given)
                    .map(|before| name_of(&before.key)),
                replaced: false,
                made_here,
                with_senders: true,
            };
            self.save(&state).await?;
            before.map(|before| before.key.clone())
        };
        // Whichever key it is now, none is being made any more.
        self.client.state_store().remove_custom_value(BEGUN_KEY).await?;
        // Now that the new one is saved, or a device that is closed in between would have none.
        if let Some(before) = before.map(Zeroizing::new)
            && before != given
        {
            self.give_up(&before).await?;
        }
        self.save_left_versions(&[]).await
    }

    /// Changes what is saved now, and not what was read a while ago: another
    /// device can have sent a new key since.
    async fn change(&self, known: &State, change: impl FnOnce(&mut State)) -> Result<State> {
        let _turn = TURN.lock().await;
        let mut state = match self.state().await? {
            Some(now) if now.key == known.key && now.version == known.version => now,
            _ => return Err(BackupError::Replaced),
        };
        change(&mut state);
        self.save(&state).await?;
        Ok(state)
    }

    /// Only with [`TURN`].
    async fn save(&self, state: &State) -> Result<()> {
        let state = Zeroizing::new(serde_json::to_vec(state)?);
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

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use matrix_sdk_base::crypto::{
        olm::{InboundGroupSession, SenderData},
        types::EventEncryptionAlgorithm,
    };
    use matrix_sdk_test::async_test;
    use ruma::{device_id, room_id, user_id};
    use vodozemac::{
        Curve25519PublicKey, Ed25519SecretKey,
        megolm::{GroupSession, SessionConfig},
    };

    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{method, path, path_regex},
    };

    use super::*;
    use crate::test_utils::mocks::MatrixMockServer;

    /// The server's backup is one with this key, and is called like that.
    async fn show(server: &MatrixMockServer, key: &SymmetricBackupKey, version: &str) {
        let backup = json!({
            "algorithm": ALGORITHM,
            "auth_data": key.auth_data(),
            "count": 0,
            "etag": "1",
            "version": version,
        });
        server.mock_room_keys_version().ok_json(backup).up_to_n_times(1).mount().await;
    }

    #[async_test]
    async fn test_a_key_that_somebody_else_knows_stays_one() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let (one, two) = (SymmetricBackupKey::new(), SymmetricBackupKey::new());
        show(&server, &one, "1").await;
        backup.enable_with_key(&one).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), None);
        backup.distrust(true).await.unwrap();
        let name = Some(name_of(&one.to_base64()));
        assert_eq!(backup.distrusted_key().await.unwrap(), name);

        // The same key again, under another name, and what was read before that is saved.
        let before = backup.state().await.unwrap().unwrap();
        show(&server, &one, "2").await;
        backup.go_over_to(&one).await.unwrap();
        assert_eq!(backup.version().await.unwrap().as_deref(), Some("2"));
        assert_eq!(backup.distrusted_key().await.unwrap(), name);
        assert!(!backup.still_counts(&before).await.unwrap());
        // It can't be asked for anything: the server has no such answer here.
        assert_eq!(backup.restore().await.unwrap(), 0);

        // Another key counts, and the user can say that nobody else had this one.
        show(&server, &two, "3").await;
        backup.go_over_to(&two).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), None);
        backup.distrust(true).await.unwrap();
        backup.distrust(false).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), None);
    }

    /// The server keeps the key of a deleted chat, and hands it out again.
    #[async_test]
    async fn test_what_was_forgotten_doesnt_come_back() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let room = room_id!("!a:localhost");
        let session = || {
            let sender = SenderData::sender_unverified(
                user_id!("@bob:localhost"),
                device_id!("BOB"),
                Ed25519SecretKey::new().public_key(),
            );
            InboundGroupSession::new(
                Curve25519PublicKey::from_bytes([1; 32]),
                Ed25519SecretKey::new().public_key(),
                room,
                &GroupSession::new(SessionConfig::version_1()).session_key(),
                sender,
                None,
                EventEncryptionAlgorithm::MegolmV1AesSha2,
                None,
                false,
            )
            .unwrap()
        };
        let key = SymmetricBackupKey::new();
        show(&server, &key, "1").await;
        backup.enable_with_key(&key).await.unwrap();
        let (gone, stays, alone) = (session(), session(), session());
        let olm = client.olm_machine().await;
        let store = olm.as_ref().unwrap().store();
        let has = async |one: &InboundGroupSession| {
            store.get_inbound_group_session(room, one.session_id()).await.unwrap().is_some()
        };
        let take = async |all: Vec<InboundGroupSession>| {
            let name = SymmetricBackup::name(&key);
            store.import_from_symmetric_backup(all, "1", &name).await.unwrap()
        };
        take(vec![gone.clone()]).await;
        backup.note_forgotten(room, &[gone.session_id().to_owned()]).await.unwrap();
        client.encryption().forget_room_keys(room).await.unwrap();
        take(vec![alone.clone(), stays.clone()]).await;
        client.encryption().forget_room_key(room, alone.session_id()).await.unwrap();
        assert!(!has(&gone).await && !has(&alone).await && has(&stays).await);

        let new = session();
        let mut all = serde_json::Map::new();
        for one in [&gone, &alone, &new] {
            let sealed = serde_json::to_value(key.seal(one).await).unwrap();
            all.insert(one.session_id().to_owned(), sealed);
        }
        // A second one for later, when somebody else can write to it.
        let late = session();
        let answer = json!({ "rooms": { room.as_str(): { "sessions": all.clone() } } });
        all.insert(
            late.session_id().to_owned(),
            serde_json::to_value(key.seal(&late).await).unwrap(),
        );
        let later = json!({ "rooms": { room.as_str(): { "sessions": all } } });
        for (answer, times) in [(answer, 1), (later, 2)] {
            Mock::given(method("GET"))
                .and(path("/_matrix/client/v3/room_keys/keys"))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer))
                .up_to_n_times(times)
                .mount(server.server())
                .await;
        }
        // The server isn't even asked for one of them.
        for one in [&gone, &alone] {
            assert!(!backup.restore_one(room, one.session_id()).await.unwrap());
        }
        assert_eq!(backup.restore().await.unwrap(), 1);
        assert!(!has(&gone).await && !has(&alone).await && has(&new).await);

        // Before the backup goes, what is only there comes, and says of nobody that they sent it.
        backup.distrust(true).await.unwrap();
        assert_eq!(backup.restore().await.unwrap(), 0);
        assert!(!has(&late).await);
        assert_eq!(backup.restore_before_it_goes().await.unwrap(), 1);
        let says_who = async |one: &InboundGroupSession| {
            let now = store.get_inbound_group_session(room, one.session_id()).await;
            !now.unwrap().unwrap().sender_data.should_recalculate()
        };
        assert!(says_who(&new).await && !says_who(&late).await);
        assert!(!has(&gone).await && !has(&alone).await);

        // And so does one that another device saved after that.
        let latest = session();
        Mock::given(method("GET"))
            .and(path_regex("^/_matrix/client/v3/room_keys/keys/[^/]+/[^/]+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(key.seal(&latest).await))
            .expect(1)
            .mount(server.server())
            .await;
        assert!(backup.restore_one(room, latest.session_id()).await.unwrap());
        assert!(has(&latest).await && !says_who(&latest).await);
    }

    /// Whoever has the password can delete the backup. It comes back, but never in
    /// the place of another one, and never with a key that somebody else knows.
    #[async_test]
    async fn test_a_backup_that_is_gone_is_made_again() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let key = SymmetricBackupKey::new();
        let none = || async {
            Mock::given(method("GET"))
                .and(path("/_matrix/client/v3/room_keys/version"))
                .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                    "errcode": "M_NOT_FOUND", "error": "No backup",
                })))
                .mount(server.server())
                .await;
        };
        show(&server, &key, "1").await;
        backup.enable_with_key(&key).await.unwrap();
        show(&server, &key, "1").await;
        assert!(backup.is_still_there().await.unwrap());
        assert!(!backup.make_again().await.unwrap());

        // Another device made one with a newer key, and this one hasn't heard of it.
        server.server().reset().await;
        for _ in 0..2 {
            show(&server, &SymmetricBackupKey::new(), "2").await;
        }
        assert!(!backup.is_still_there().await.unwrap());
        assert!(!backup.is_enabled().await.unwrap());
        assert!(!backup.make_again().await.unwrap());

        // Somebody deleted it.
        server.server().reset().await;
        none().await;
        Mock::given(method("POST"))
            .and(path("/_matrix/client/v3/room_keys/version"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "version": "3" })))
            .expect(1)
            .mount(server.server())
            .await;
        backup.distrust(true).await.unwrap();
        assert!(!backup.make_again().await.unwrap());
        backup.distrust(false).await.unwrap();
        assert!(backup.make_again().await.unwrap());
        assert_eq!(backup.version().await.unwrap().as_deref(), Some("3"));
        // The first one is still to be deleted, in case it was only hidden.
        assert_eq!(backup.state().await.unwrap().unwrap().old, ["1"]);
        assert!(!backup.make_again().await.unwrap());

        // A key that was given up stays so.
        backup.note_given_up("OTHER", vec![SymmetricBackup::name(&key)]).await.unwrap();
        assert!(!backup.make_again().await.unwrap());
    }

    /// A server that doesn't hand the backup out can't keep a new key away.
    #[async_test]
    async fn test_a_new_key_waits_for_no_answer() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let key = SymmetricBackupKey::new();
        show(&server, &key, "1").await;
        backup.enable_with_key(&key).await.unwrap();
        backup.distrust(true).await.unwrap();
        Mock::given(method("GET"))
            .and(path("/_matrix/client/v3/room_keys/keys"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "errcode": "M_FORBIDDEN", "error": "No",
            })))
            .mount(server.server())
            .await;
        assert!(backup.restore_before_it_goes().await.is_err());
        backup.prepare_renewal().await.unwrap();
        assert!(backup.state().await.unwrap().unwrap().next.is_some());
    }

    /// Another device says it before this one gets the key.
    #[async_test]
    async fn test_what_is_said_of_a_key_waits_for_it() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let key = SymmetricBackupKey::new();
        let name = name_of(&key.to_base64());
        backup.distrust_key(&name).await.unwrap();
        show(&server, &key, "1").await;
        backup.enable_with_key(&key).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), Some(name));
    }

    #[async_test]
    async fn test_no_other_device_pushes_a_name_out() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let (one, two) = (SymmetricBackupKey::new(), SymmetricBackupKey::new());
        for (key, version) in [(&one, "1"), (&two, "2")] {
            show(&server, key, version).await;
            backup.enable_with_key(key).await.unwrap();
        }
        assert!(backup.is_over(&one).await.unwrap());
        // Also if the app was closed right after it had saved the new one.
        client.state_store().remove_custom_value(OVER_KEY).await.unwrap();
        assert!(backup.is_over(&one).await.unwrap() && !backup.is_over(&two).await.unwrap());
        assert_eq!(backup.given_up_to_tell().await.unwrap(), [name_of(&one.to_base64())]);
        backup.give_up(&one.to_base64()).await.unwrap();
        let name = |number: usize| format!("{number:0>43}");
        let names = |from| (from..from + 5 * MOST_NAMES).map(name).collect();
        backup.note_given_up("THIEF", names(0)).await.unwrap();
        backup.note_given_up("THIEF", names(7000)).await.unwrap();
        assert!(backup.is_over(&one).await.unwrap());
        assert_eq!(backup.given_up().await.unwrap().len(), MOST_NAMES + 1);

        let junk = ["", "short", &"a".repeat(44), &"é".repeat(21), &"-".repeat(43)];
        let before = backup.given_up().await.unwrap();
        backup.note_given_up("THIEF", junk.map(str::to_owned).to_vec()).await.unwrap();
        assert_eq!(backup.given_up().await.unwrap(), before);
        assert!(backup.is_enabled().await.unwrap());

        // Nor one device further on, neither its own names nor what others said.
        let three = SymmetricBackupKey::new();
        backup.note_given_up("LAPTOP", vec![SymmetricBackup::name(&three)]).await.unwrap();
        let next = server.client_builder().build().await;
        let next = next.encryption().symmetric_backup();
        next.note_given_up("THIEF", names(9000)).await.unwrap();
        next.note_given_up("PHONE", backup.given_up_to_tell().await.unwrap()).await.unwrap();
        next.note_given_up("THIEF", names(20_000)).await.unwrap();
        assert!(next.is_over(&one).await.unwrap());
        assert!(next.is_over(&three).await.unwrap());

        backup.note_given_up("LAPTOP", vec![SymmetricBackup::name(&two)]).await.unwrap();
        assert!(!backup.is_enabled().await.unwrap());
    }

    /// The device that removes another one may not have the newest key yet, and
    /// says nothing about it.
    #[async_test]
    async fn test_a_key_that_a_removed_device_has_is_no_longer_trusted() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let out = |device: &str| BTreeSet::from([device.to_owned()]);
        let (one, two) = (SymmetricBackupKey::new(), SymmetricBackupKey::new());
        let name = SymmetricBackup::name(&one);
        backup.note_who_has(&name, ["PHONE", "LOST"].map(str::to_owned)).await.unwrap();
        show(&server, &one, "1").await;
        backup.enable_with_key(&one).await.unwrap();
        backup.distrust_what_they_have(&out("OTHER")).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), None);
        backup.distrust_what_they_have(&out("LOST")).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), Some(name.clone()));

        // One that isn't in use here yet, and one that it never had.
        backup.note_who_has(&SymmetricBackup::name(&two), out("PHONE")).await.unwrap();
        backup.distrust_what_they_have(&out("LOST")).await.unwrap();
        show(&server, &two, "2").await;
        backup.go_over_to(&two).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), None);
        // The key in use stays in the list, however many others are named.
        for _ in 0..2 * MOST_KEYS {
            let other = SymmetricBackup::name(&SymmetricBackupKey::new());
            backup.note_who_has(&other, out("LOST")).await.unwrap();
        }
        assert_eq!(backup.who_has(&SymmetricBackup::name(&two)).await.unwrap(), out("PHONE"));

        // Nor does another device fill that with names, so that a removed one doesn't fit any more.
        let name = SymmetricBackup::name(&two);
        let many = (0..2 * MOST_DEVICES).map(|one| format!("D{one}"));
        backup.hear_who_has(&name, many).await.unwrap();
        assert_eq!(backup.who_has(&name).await.unwrap().len(), MOST_DEVICES);
        backup.note_who_has(&name, out("GONE")).await.unwrap();
        backup.distrust_what_they_have(&out("GONE")).await.unwrap();
        assert_eq!(backup.distrusted_key().await.unwrap(), Some(name));
    }

    /// A new device takes what is in the backup, and hears only then that
    /// somebody else could write to it since another device was removed.
    #[async_test]
    async fn test_what_a_removed_device_could_have_written_names_no_sender() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let room = room_id!("!a:localhost");
        let session = || {
            let sender = SenderData::sender_unverified(
                user_id!("@bob:localhost"),
                device_id!("BOB"),
                Ed25519SecretKey::new().public_key(),
            );
            InboundGroupSession::new(
                Curve25519PublicKey::from_bytes([1; 32]),
                Ed25519SecretKey::new().public_key(),
                room,
                &GroupSession::new(SessionConfig::version_1()).session_key(),
                sender,
                None,
                EventEncryptionAlgorithm::MegolmV1AesSha2,
                None,
                false,
            )
            .unwrap()
        };
        let (theirs, other) = (session(), session());
        let (one, two) = (SymmetricBackupKey::new(), SymmetricBackupKey::new());
        let olm = client.olm_machine().await;
        let store = olm.as_ref().unwrap().store();
        for (key, session) in [(&one, &theirs), (&two, &other)] {
            let name = SymmetricBackup::name(key);
            let sessions = vec![session.clone()];
            store.import_from_symmetric_backup(sessions, "1", &name).await.unwrap();
        }
        let says_who = async |session: &InboundGroupSession| {
            let now = store.get_inbound_group_session(room, session.session_id()).await;
            !now.unwrap().unwrap().sender_data.should_recalculate()
        };
        let out = |at: u64| BTreeMap::from([("LOST".to_owned(), at)]);
        let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());
        let day = 24 * 60 * 60 * 1000;

        // Nobody knows yet that the removed one had that key.
        assert_eq!(backup.doubt_what_they_wrote(&out(now - day)).await.unwrap(), 0);
        let has = ["PHONE", "LOST"].map(str::to_owned);
        backup.note_who_has(&SymmetricBackup::name(&one), has).await.unwrap();
        let lost = BTreeSet::from(["LOST".to_owned()]);
        backup.distrust_what_they_have(&lost).await.unwrap();
        // It was still the user's when this one took the keys.
        assert_eq!(backup.doubt_what_they_wrote(&out(now + day)).await.unwrap(), 0);
        assert!(says_who(&theirs).await);

        assert_eq!(backup.doubt_what_they_wrote(&out(now - day)).await.unwrap(), 1);
        assert!(!says_who(&theirs).await && says_who(&other).await);
        assert_eq!(backup.doubt_what_they_wrote(&out(now - day)).await.unwrap(), 0);
        // In another backup it says nothing more about them either.
        let kept = store.get_inbound_group_session(room, theirs.session_id()).await;
        let sealed = two.seal(&kept.unwrap().unwrap()).await;
        let opened = two.open(room, theirs.session_id(), &sealed).unwrap();
        assert!(opened.has_been_imported() && opened.from_backup().is_none());

        // The same key from a device that got it from Bob.
        let name = SymmetricBackup::name(&two);
        store.import_from_symmetric_backup(vec![theirs.clone()], "2", &name).await.unwrap();
        assert!(says_who(&theirs).await);
    }

    /// What takes a while doesn't bring the key back that was in use before.
    #[async_test]
    async fn test_nothing_brings_an_older_key_back() {
        let server = MatrixMockServer::new().await;
        let client = server.client_builder().build().await;
        let backup = client.encryption().symmetric_backup();
        let (one, two) = (SymmetricBackupKey::new(), SymmetricBackupKey::new());
        show(&server, &one, "1").await;
        backup.enable_with_key(&one).await.unwrap();
        assert!(!backup.was_made_here().await.unwrap());
        let before = backup.state().await.unwrap().unwrap();
        show(&server, &two, "2").await;
        backup.go_over_to(&two).await.unwrap();
        let changed = backup.change(&before, |state| state.old.clear()).await;
        assert!(matches!(changed, Err(BackupError::Replaced)));
        assert_eq!(backup.key().await.unwrap(), Some(two));
    }
}
