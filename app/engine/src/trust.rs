//! Devices, identities, the recovery key and the encrypted backup.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak, atomic::Ordering},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room, RoomMemberships, ToDeviceMessage,
    encryption::identities::Device,
    encryption::{
        VerificationState,
        identities::UserIdentity,
        secret_storage::{SecretStorageError, SecretStorageKey},
        symmetric_backup::{BackupError, SymmetricBackup},
        verification::{
            SasState, SasVerification, Verification, VerificationRequest, VerificationRequestState,
        },
    },
    room::RoomMember,
    ruma::{
        DeviceId, OwnedDeviceId, OwnedUserId, UserId,
        api::client::uiaa::AuthData,
        events::key::verification::{
            VerificationMethod, cancel::CancelCode, request::ToDeviceKeyVerificationRequestEvent,
        },
        events::secret::request::SecretName,
        events::secret_storage::default_key::{
            SecretStorageDefaultKeyEvent, SecretStorageDefaultKeyEventContent,
        },
        events::{AnySyncTimelineEvent, AnyToDeviceEventContent},
        serde::Raw,
    },
};
use matrix_sdk_base::{
    crypto::{CertificateState, CollectStrategy, backups::symmetric::SymmetricBackupKey},
    deserialized_responses::{EncryptionInfo, VerificationState as MessageState},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{Active, Engine, Error, Result, account, devices, done, parse};

/// What protects the account right now. All of it is read from live state.
#[derive(Serialize)]
pub(crate) struct Protection {
    /// The server showed a security identity of this account.
    pub identity: bool,
    /// This device was approved with the recovery key or another device.
    pub device_approved: bool,
    /// The user has a recovery key.
    pub recovery: bool,
    /// Without a connection it can stay open whether there is a recovery key.
    pub recovery_known: bool,
    /// Room keys are backed up, encrypted with a symmetric key.
    pub backup: bool,
    /// A device that was removed knows the key of it.
    pub backup_shared: bool,
    /// Without all keys of the identity this device can't make a recovery key.
    pub keys_here: bool,
    /// The server hasn't taken the newest keys for a while.
    pub backup_late: bool,
    /// The server hasn't refused to show this device's certificate to others.
    pub certificate_shown: bool,
    /// The keys that new conversations start with.
    pub key_exchange: &'static str,
}

impl Protection {
    pub fn phase(&self) -> &'static str {
        if !self.device_approved {
            "needs_approval"
        } else if self.recovery_known && !self.recovery && self.keys_here {
            "needs_recovery"
        } else {
            "ready"
        }
    }
}

/// What is missing in someone's security keys, if something is. Their app has to know certificates
/// (docs/DESIGN.md, section 8a), and the server has to show them.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Keys {
    /// Someone from before there were certificates, whose app makes none yet. It goes on as it was.
    Older,
    /// Someone new without a certificate. Nothing is sent.
    NeedsUpdate,
    /// They had a certificate, and none of the devices that the server shows now has one. Nothing
    /// is sent.
    Incomplete,
}

impl Keys {
    pub async fn of(client: &Client, user: &UserId) -> Result<Option<Self>> {
        let devices = client.encryption().get_user_devices(user).await?;
        Ok(match devices.certificates() {
            CertificateState::NotYet => Some(Self::Older),
            CertificateState::Missing => Some(Self::NeedsUpdate),
            CertificateState::Gone => Some(Self::Incomplete),
            CertificateState::Valid | CertificateState::NoDevice => None,
        })
    }

    pub fn stop_sending(self) -> bool {
        self != Self::Older
    }

    /// Why nothing is sent to these people.
    pub fn error(self, people: &str) -> Error {
        match self {
            Self::Incomplete => Error::new(
                "keys_incomplete",
                format!("The security keys of {people} are incomplete, so nothing is sent."),
            ),
            _ => Error::new(
                "needs_update",
                format!("{people} must update Nacre before you can write."),
            ),
        }
    }
}

/// How often one person can ask to compare pictures.
const COMPARISONS_AN_HOUR: usize = 5;
const HOUR: Duration = Duration::from_secs(60 * 60);

/// Followed by a person: the changed identity that this device told its user about first. What they
/// ask that person counts for this one, and not for another that the server shows afterwards.
const TOLD: &str = "nacre.told.";
pub(crate) const DIFFERENT: &[u8] = b"nacre.different";

/// A device that has just signed in can ask before the server has its keys. So the server is asked for them
/// after these pauses.
const STRANGER_AGAIN: [Duration; 6] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(10),
    Duration::from_secs(30),
];

/// So many tries, one a minute, until the app says that the newest keys aren't in the backup.
const LATE: usize = 5;
const BACKUP_KEY_EVENT: &str = "io.github.orion2809.backup_key";
/// Such keys from other devices, until the server let this one use one of them.
const NEW_BACKUP_KEY: &[u8] = b"nacre.new_backup_keys";
/// More of them than anybody has devices.
const MOST_WAIT: usize = 50;

#[derive(Serialize, Deserialize)]
struct BackupKey {
    key: String,
    /// Names of the ones before it. The server can keep an old message like this one, and pass it on when a
    /// removed device knows that key.
    #[serde(default)]
    over: Vec<String>,
    /// Whether the device that sends it made it. One that only passes it on may have it from a device that
    /// was removed since.
    #[serde(default)]
    made: bool,
    /// The devices that have it, as far as that one knows. Once one of them is removed, nothing is taken
    /// from the backup any more, also where nobody had heard of this key when that happened.
    #[serde(default)]
    with: BTreeSet<String>,
    /// The devices that were removed, as in `own`. The server could hold that message back, and pass this one on:
    /// what a removed device wrote into the backup before would go into the new one as if it were right.
    #[serde(default)]
    out: BTreeMap<OwnedDeviceId, u64>,
    #[serde(default)]
    out_since: BTreeMap<OwnedDeviceId, u64>,
    #[serde(default)]
    out_here: BTreeSet<OwnedDeviceId>,
}

#[derive(Clone)]
pub(crate) enum Flow {
    Request(VerificationRequest),
    Sas(SasVerification),
}

/// Take back what this device asked, and what it was in the middle of. Nobody can answer here any more.
/// A question from someone else that nobody has answered stays: another device can do that.
pub(crate) async fn stop_checks(active: &Active) {
    let flows: Vec<_> = active
        .verifications
        .lock()
        .await
        .values()
        .cloned()
        .collect();
    for flow in flows {
        let stopped = match flow {
            Flow::Request(request)
                if request.is_done()
                    || request.is_cancelled()
                    || !request.we_started()
                        && matches!(
                            request.state(),
                            VerificationRequestState::Requested { .. }
                        ) =>
            {
                continue;
            }
            Flow::Request(request) => request.cancel().await,
            Flow::Sas(sas) if sas.is_done() || sas.is_cancelled() => continue,
            Flow::Sas(sas) => sas.cancel().await,
        };
        if let Err(error) = stopped {
            tracing::info!("A check may go on for the other side: {error}");
        }
    }
}

#[derive(Deserialize)]
struct Unlock {
    recovery_key: String,
}

#[derive(Deserialize)]
struct UserArg {
    user: OwnedUserId,
}

/// Someone's security identity as `trust.changed` showed it.
#[derive(Deserialize)]
struct Shown {
    user: OwnedUserId,
    identity: String,
}

#[derive(Deserialize)]
struct DeviceArg {
    device: OwnedDeviceId,
    name: Option<String>,
    password: Option<String>,
}

#[derive(Deserialize)]
struct Start {
    /// Someone else, or nobody for one of the user's own devices.
    user: Option<OwnedUserId>,
    /// One of the user's own that waits to be approved. Without it all that are approved are asked.
    device: Option<OwnedDeviceId>,
}

#[derive(Deserialize)]
struct FlowArg {
    flow: String,
}

const ALONE: &str = "The server shows no other approved device of yours. Use your recovery key.";

/// The entry of the account with the key of the backup.
const BACKUP_SECRET: &str = "io.github.orion2809.megolm_backup.v1";

/// What is written from now on gets new keys. Those in use are in the backup from before already, and whoever has the old
/// recovery key and a copy of that would go on reading with them for up to a day.
async fn begin_new_keys(client: &Client) {
    for room in client.joined_rooms() {
        if let Err(error) = room.discard_room_key().await {
            tracing::warn!("A key from before stays in use for now: {error}");
        }
    }
}

/// For which key of the backup this device has begun new keys.
const BEGUN_FOR: &str = "nacre.keys.begun_for";

/// The same, if the backup here has another key than the last time, however that came and also if the app was closed
/// right after it.
async fn begin_new_keys_if_due(client: &Client) {
    if let Err(error) = begin_new_keys_for_another(client).await {
        tracing::warn!("It isn't known whether new keys are due: {error}");
    }
}

async fn begin_new_keys_for_another(client: &Client) -> Result<()> {
    let Some(key) = client.encryption().symmetric_backup().key().await? else {
        return Ok(());
    };
    let name = SymmetricBackup::name(&key).into_bytes();
    let store = client.state_store();
    let before = store.get_custom_value(BEGUN_FOR.as_bytes()).await?;
    if before.as_ref() == Some(&name) {
        return Ok(());
    }
    if before.is_some() {
        begin_new_keys(client).await;
    }
    store.set_custom_value(BEGUN_FOR.as_bytes(), name).await?;
    Ok(())
}

/// Is there a recovery key? What this device already knows comes first, so that the app also opens
/// without a connection and doesn't wait for a slow one. `None` when only the server could say.
async fn has_recovery(client: &Client) -> Option<bool> {
    let known = client
        .account()
        .account_data::<SecretStorageDefaultKeyEventContent>()
        .await;
    match known {
        Ok(Some(content)) => match content.deserialize() {
            Ok(content) => return Some(!opens_nothing(client, &content.key_id).await),
            // Somebody started over, see `leave_old_identity`. Or the server said so once, and it isn't true.
            Err(_) if Engine::has_left_old_identity(client).await.unwrap_or(false) => {
                return Some(false);
            }
            Err(_) => (),
        },
        Ok(None) | Err(_) => (),
    }
    let storage = client.encryption().secret_storage();
    let answer = storage.is_enabled();
    match tokio::time::timeout(Duration::from_secs(10), answer).await {
        Ok(Ok(enabled)) => Some(enabled),
        _ => None,
    }
}

/// Whether the last word here is that there's none any more, see `leave_old_identity`.
async fn was_given_up(client: &Client) -> bool {
    let account = client.account();
    let known = account.account_data::<SecretStorageDefaultKeyEventContent>();
    matches!(known.await, Ok(Some(content)) if content.deserialize().is_err())
}

/// Two devices that make a recovery key at the same moment can write over each other. Then the one that the account names
/// opens none of what is there. While a device writes that's so for a moment, too.
async fn opens_nothing(client: &Client, key: &str) -> bool {
    static SINCE: std::sync::Mutex<Option<(String, Instant)>> = std::sync::Mutex::new(None);
    const WRITES: Duration = Duration::from_secs(10 * 60);
    let mut is_shut = false;
    let signing = ["master", "self_signing", "user_signing"];
    let signing = signing.map(|name| format!("m.cross_signing.{name}"));
    // Without the key of the backup it brings back no message.
    for kind in signing.into_iter().chain([BACKUP_SECRET.to_owned()]) {
        let there = client.account().account_data_raw(kind.into()).await;
        let Ok(Some(there)) = there else { continue };
        let there: Value = there.deserialize_as_unchecked().unwrap_or_default();
        is_shut |= there["encrypted"].as_object().is_some_and(|all| {
            // One that was emptied says nothing about this key.
            !all.is_empty() && !all.contains_key(key)
        });
    }
    let mut since = SINCE.lock().expect("not poisoned");
    if !is_shut {
        *since = None;
        return false;
    }
    let (_, began) = match &*since {
        Some(since) if since.0 == key => since.clone(),
        _ => since.insert((key.to_owned(), Instant::now())).clone(),
    };
    began.elapsed() > WRITES
}

/// This person's other devices, as far as they're approved.
pub(crate) async fn own_other_devices(client: &Client) -> Result<Vec<Device>> {
    let user = client.user_id().expect("signed in");
    let all = client.encryption().get_user_devices(user).await?;
    let devices = all.devices().filter(|device| {
        device.is_cross_signed_by_owner() && Some(device.device_id()) != client.device_id()
    });
    Ok(devices.collect())
}

/// Without those that were removed here, and those that may have come from one of them. The others' apps
/// still write to such a device for as long as the server shows it, so the list of devices has it all the
/// same.
pub(crate) async fn devices_to_tell(client: &Client) -> Result<Vec<Device>> {
    let mut devices = own_other_devices(client).await?;
    let unclear = crate::devices::unclear(client).await?;
    devices.retain(|device| !device.is_blacklisted() && !unclear(&crate::devices::mark(device)));
    Ok(devices)
}

/// The approved device of this person that sent it, encrypted. The server can't say so. One that was removed
/// here has nothing to say any more.
async fn own_sender(client: &Client, message: &ToDeviceMessage) -> Option<Device> {
    let info = message.encryption_info.as_ref()?;
    let is_own = Some(&*info.sender) == client.user_id();
    if !is_own || info.verification_state != MessageState::Verified {
        return None;
    }
    let (encryption, name) = (client.encryption(), info.sender_device.as_ref()?);
    let device = crate::error::patiently(|| encryption.get_device(&info.sender, name)).await;
    let device = device.ok()?.filter(|device| !device.is_blacklisted())?;
    // Somebody can have compared it once more since, and that says nothing about why it was removed.
    let is_out = crate::devices::is_out(client, device.user_id(), device.device_id()).await;
    (!is_out).then_some(device)
}

/// All the devices of this user go on with somebody whom they accepted or compared on this one.
async fn tell_own_devices(account: &Weak<Active>, user: &UserId) {
    for wait in [0, 10, 60, 300] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let Some(active) = account.upgrade() else {
            return;
        };
        match crate::own::tell_about(&active.client, user).await {
            Ok(()) => return,
            Err(error) => {
                tracing::warn!("The other devices don't know a new identity yet: {error}");
            }
        }
    }
}

/// The same, and nothing if the user still has to say whether that device is theirs.
pub(crate) async fn own_device_of(client: &Client, message: &ToDeviceMessage) -> Option<Device> {
    let device = own_sender(client, message).await?;
    let unclear = crate::error::patiently(|| crate::devices::unclear(client)).await;
    (!unclear.ok()?(&crate::devices::mark(&device))).then_some(device)
}

/// A backup key that another device of this user sent. It waits here until the server says that its backup
/// has that key.
#[derive(Serialize, Deserialize)]
struct WaitingKey {
    key: String,
    #[serde(default)]
    over: Vec<String>,
    #[serde(default)]
    made: bool,
    #[serde(default)]
    with: BTreeSet<String>,
    #[serde(default)]
    out: BTreeMap<OwnedDeviceId, u64>,
    #[serde(default)]
    out_since: BTreeMap<OwnedDeviceId, u64>,
    #[serde(default)]
    out_here: BTreeSet<OwnedDeviceId>,
    /// The device that sent it, and the fingerprint of the identity that this user had then.
    from: String,
    identity: Option<String>,
}

impl Drop for WaitingKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.key);
    }
}

/// The keys that wait, one from each device: whatever one of them sends, it takes no other's place.
async fn waiting_keys(client: &Client) -> Result<Vec<WaitingKey>> {
    let waiting = client.state_store().get_custom_value(NEW_BACKUP_KEY);
    let waiting = waiting.await?.map(zeroize::Zeroizing::new);
    Ok(waiting
        .and_then(|waiting| serde_json::from_slice(&waiting).ok())
        .unwrap_or_default())
}

async fn save_waiting_keys(client: &Client, waiting: &[WaitingKey]) -> Result<()> {
    if waiting.is_empty() {
        return forget_waiting_keys(client).await;
    }
    let store = client.state_store();
    store
        .set_custom_value(NEW_BACKUP_KEY, serde_json::to_vec(waiting)?)
        .await?;
    Ok(())
}

async fn forget_waiting_keys(client: &Client) -> Result<()> {
    let store = client.state_store();
    store.remove_custom_value(NEW_BACKUP_KEY).await?;
    Ok(())
}

pub(crate) async fn own_fingerprint(client: &Client) -> Result<Option<String>> {
    let user = client.user_id().expect("signed in");
    let identity = client.encryption().get_user_identity(user).await?;
    Ok(identity.and_then(|identity| identity.fingerprint()))
}

/// The user has got a new identity since this device was approved for the first time.
const OTHER_IDENTITY: &[u8] = b"nacre.identity.other";

/// Whether the user has started over, as far as this device knows by itself.
pub(crate) async fn has_started_over(client: &Client) -> Result<bool> {
    let store = client.state_store();
    Ok(store.get_custom_value(LEFT_FOR).await?.is_some()
        || store.get_custom_value(OTHER_IDENTITY).await?.is_some())
}

pub(crate) async fn note_other_identity(client: &Client) -> Result<()> {
    let store = client.state_store();
    Ok(store
        .set_custom_value(OTHER_IDENTITY, vec![1])
        .await
        .map(drop)?)
}

/// Those that it didn't reach.
async fn send_backup_key(
    client: &Client,
    devices: Vec<&Device>,
    key: &SymmetricBackupKey,
) -> Result<Vec<OwnedDeviceId>> {
    let backup = client.encryption().symmetric_backup();
    let name = SymmetricBackup::name(key);
    let (devices, not) = crate::devices::may_hear(client, devices).await?;
    if devices.is_empty() {
        return Ok(not);
    }
    let own = client.device_id().into_iter();
    let who = own.chain(devices.iter().map(|device| device.device_id()));
    // Before it's sent. It can get there although this device hears of an error.
    backup
        .note_who_has(&name, who.map(ToString::to_string))
        .await?;
    // One of them can have been removed in between, and then nobody else would look at this note.
    crate::devices::distrust_what_they_have(client).await?;
    let over = backup.given_up_to_tell().await?;
    let mut had_one = BTreeSet::new();
    for name in &over {
        had_one.extend(backup.who_has(name).await?);
    }
    let (out, out_since, out_here) = crate::own::who_is_out_in_short(client, &had_one).await?;
    let message = BackupKey {
        out,
        out_since,
        out_here,
        key: key.to_base64().to_string(),
        over,
        made: backup.was_made_here().await?,
        with: backup.who_has(&name).await?,
    };
    let content: Raw<AnyToDeviceEventContent> = Raw::new(&message)?.cast_unchecked();
    let strategy = CollectStrategy::IdentityBasedStrategy;
    let missed = client
        .encryption()
        .encrypt_and_send_raw_to_device(devices, BACKUP_KEY_EVENT, content, strategy)
        .await?;
    let missed = missed.into_iter().map(|(_, device)| device);
    Ok(missed.chain(not).collect())
}

/// Which devices got the key of the backup from this one, and of which.
const GIVEN: &[u8] = b"nacre.backup.given";
/// A device that has just been approved may not know yet that this one is approved, and throws the key
/// away then. So it gets it a few times.
const GIVE: u8 = 3;
const GIVE_AGAIN: u64 = 60 * 1000;

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Given {
    version: String,
    /// How often, and when for the last time.
    devices: BTreeMap<String, (u8, u64)>,
}

/// Give the key of the backup to those of the user's approved devices that don't have it from this one. One
/// that was approved with pictures gets it nowhere else, and couldn't open anything from before. Returns
/// whether all got it.
pub(crate) async fn give_backup_key(client: &Client, devices: &[&Device]) -> Result<bool> {
    let backup = client.encryption().symmetric_backup();
    let (Some(version), Some(key)) = (backup.version().await?, backup.key().await?) else {
        return Ok(true);
    };
    let store = client.state_store();
    let saved = store.get_custom_value(GIVEN).await?;
    let saved = saved.and_then(|saved| serde_json::from_slice::<Given>(&saved).ok());
    let before = saved
        .filter(|saved| saved.version == version)
        .unwrap_or_default();
    let now = crate::disappearing::now();
    let there = devices.iter().copied().filter(|one| !one.is_blacklisted());
    let there: Vec<_> = there.map(|one| (devices::mark(one), one)).collect();
    let is_due = |mark: &str| {
        let (times, last) = before.devices.get(mark).copied().unwrap_or_default();
        times < GIVE && now.abs_diff(last) >= GIVE_AGAIN
    };
    let due: Vec<_> = there.iter().filter(|(mark, _)| is_due(mark)).collect();
    if due.is_empty() {
        return Ok(true);
    }
    let missed = send_backup_key(client, due.iter().map(|(_, one)| *one).collect(), &key).await?;
    let mut given = Given {
        version,
        devices: before.devices.clone(),
    };
    given
        .devices
        .retain(|mark, _| there.iter().any(|(one, _)| one == mark));
    for (mark, one) in due {
        if !missed.iter().any(|id| id == one.device_id()) {
            let (times, last) = given.devices.entry(mark.clone()).or_default();
            (*times, *last) = (*times + 1, now);
        }
    }
    store
        .set_custom_value(GIVEN, serde_json::to_vec(&given)?)
        .await?;
    Ok(missed.is_empty())
}

/// It was away for so long that the server doesn't have what it was sent any more, and it asks what it missed. The key
/// can be another one by now.
pub(crate) async fn give_backup_key_again(client: &Client, device: &Device) -> Result<()> {
    let mark = devices::mark(device);
    if devices::unclear(client).await?(&mark) || devices::unheard(client).await?(&mark) {
        return Ok(());
    }
    let backup = client.encryption().symmetric_backup();
    if backup.version().await?.is_none() {
        return Ok(());
    }
    let Some(key) = backup.key().await? else {
        return Ok(());
    };
    // Should this one get lost, it's sent again with the next look at the devices, see `give_backup_key`.
    let store = client.state_store();
    let saved = store.get_custom_value(GIVEN).await?;
    if let Some(mut given) = saved.and_then(|saved| serde_json::from_slice::<Given>(&saved).ok())
        && given.devices.remove(&mark).is_some()
    {
        store
            .set_custom_value(GIVEN, serde_json::to_vec(&given)?)
            .await?;
    }
    send_backup_key(client, vec![device], &key).await?;
    Ok(())
}

/// One question for the pictures after the other. The last one, and which of the user's own devices it was
/// for.
static ASKING: tokio::sync::Mutex<Option<(String, Option<OwnedDeviceId>)>> =
    tokio::sync::Mutex::const_new(None);

/// There as long as a new recovery key was made and nobody said that they have it.
const NEW_RECOVERY: &[u8] = b"nacre.recovery.new";
/// The identity for which everything from before it was taken from the account.
const LEFT_FOR: &[u8] = b"nacre.identity.left_old_for";

/// A recovery key that was made here, and that nobody has seen yet.
#[derive(Serialize, Deserialize)]
struct Unseen {
    /// The names of the one that the account had, here and at the server, and of the new one.
    before: Vec<String>,
    made: Option<String>,
    /// The account never had one that somebody has seen.
    #[serde(default)]
    first: bool,
}

impl Unseen {
    async fn load(client: &Client) -> Option<Self> {
        let saved = client.state_store().get_custom_value(NEW_RECOVERY).await;
        serde_json::from_slice(&saved.ok()??).ok()
    }

    async fn save(&self, client: &Client) -> Result<()> {
        let store = client.state_store();
        store
            .set_custom_value(NEW_RECOVERY, serde_json::to_vec(self)?)
            .await
            .map_err(matrix_sdk::Error::from)?;
        Ok(())
    }
}

async fn recovery_before(client: &Client) -> Result<Vec<String>> {
    let storage = client.encryption().secret_storage();
    let there = storage.fetch_default_key_id().await?;
    let there = there.and_then(|content| content.deserialize().ok());
    let there = there.map(|content| content.key_id);
    Ok(there
        .into_iter()
        .chain(recovery_in_use(client).await)
        .collect())
}

/// After so many minutes the app looks whether the server still has the backup, also if nothing new goes there.
const LOOK_FOR_BACKUP: u64 = 6 * 60;

/// The version of the backup that this device has fetched as a whole.
const FETCHED_BACKUP: &[u8] = b"nacre.backup.fetched";

/// Whether this device may make a backup again that the server has no more. Not one that isn't approved, because the
/// user may have started over elsewhere. And not while a newer key waits here.
async fn can_come_back(client: &Client) -> bool {
    let own = client.encryption().get_own_device().await;
    let is_approved = matches!(own, Ok(Some(own)) if own.is_cross_signed_by_owner());
    // After somebody started over, the key from before would bring back what whoever has the old recovery key opens.
    let is_over = was_given_up(client).await || matches!(has_recovery(client).await, Some(false));
    is_approved
        && !is_over
        && matches!(waiting_keys(client).await, Ok(waiting) if waiting.is_empty())
}

/// Nothing is missing either if there's no backup, or if it was made here.
async fn is_history_here(client: &Client) -> Result<bool> {
    let backup = client.encryption().symmetric_backup();
    let Some(version) = backup.version().await? else {
        return Ok(true);
    };
    if backup.was_made_here().await? {
        return Ok(true);
    }
    let fetched = client.state_store().get_custom_value(FETCHED_BACKUP).await;
    Ok(fetched.map_err(matrix_sdk::Error::from)? == Some(version.into_bytes()))
}

/// All of it comes once more, see [`Engine::bring_history`].
pub(crate) async fn fetch_again(client: &Client) -> Result<()> {
    let store = client.state_store();
    Ok(store.remove_custom_value(FETCHED_BACKUP).await.map(drop)?)
}

/// The backup that another device made just now, and when this one went over to it. That one fills it only after it has
/// told the others.
const FILLING: &[u8] = b"nacre.backup.filling";
const FILLS: u64 = 10 * 60 * 1000;

/// Whether the other device may still be filling it.
async fn is_being_filled(client: &Client, version: &str) -> Result<bool, BackupError> {
    let noted = client.state_store().get_custom_value(FILLING).await;
    let noted = noted.map_err(matrix_sdk::Error::from)?;
    let noted = noted
        .and_then(|noted| serde_json::from_slice::<(String, crate::clock::Moment)>(&noted).ok());
    Ok(noted.is_some_and(|(filling, at)| {
        filling == version && at.at_most(crate::clock::Moment::now()) < FILLS
    }))
}

async fn note_that_its_filled(client: &Client) -> Result<()> {
    let backup = client.encryption().symmetric_backup();
    if let Some(version) = backup.server_backup().await?.map(|backup| backup.version) {
        let noted = serde_json::to_vec(&(version, crate::clock::Moment::now()))?;
        let store = client.state_store();
        store.set_custom_value(FILLING, noted).await?;
    }
    Ok(())
}

/// It's one answer of many megabytes for somebody with many chats, so nobody asks for it while it's on its way.
/// Returns how many keys were new, and whether that was all.
async fn whole_backup(client: &Client) -> Result<(usize, bool), BackupError> {
    /// A version whose answers were shorter than what the server says that it has, and how often.
    static SHORT: std::sync::Mutex<Option<(String, u8)>> = std::sync::Mutex::new(None);
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = if let Ok(first) = ONE.try_lock() {
        first
    } else {
        let second = ONE.lock().await;
        if is_history_here(client).await.unwrap_or(false) {
            return Ok((0, true));
        }
        second
    };
    let backup = client.encryption().symmetric_backup();
    let version = backup.version().await?;
    let is_half = match &version {
        Some(version) => is_being_filled(client, version).await?,
        None => false,
    };
    // If a device was removed that had it, what comes from there says nothing about who wrote a message.
    let (count, there) = backup.restore_whatever_it_is().await?;
    crate::senders::look();
    // The server can answer with less than it has, and nobody would ever ask again. A few can be spent meanwhile.
    let says = backup.server_backup().await.ok().flatten();
    let says = says.filter(|one| Some(&one.version) == version.as_ref());
    let says = says.map_or(0, |one| one.count);
    let mut is_short = (there as u64) < says.saturating_sub(says / 20);
    if is_short {
        tracing::warn!("The backup came with {there} keys, and {says} are said to be there");
        // Whoever counts wrongly each time would send it once more after every break.
        let mut short = SHORT.lock().expect("not poisoned");
        let before = short
            .take()
            .filter(|(one, _)| Some(one) == version.as_ref());
        let often = before.map_or(0, |(_, often)| often) + 1;
        is_short = often < 3;
        *short = version.clone().map(|version| (version, often));
    }
    if is_half || is_short {
        return Ok((count, false));
    }
    if let Some(version) = version
        && backup.version().await?.as_ref() == Some(&version)
    {
        let store = client.state_store();
        let noted = store.set_custom_value(FETCHED_BACKUP, version.into_bytes());
        noted.await.map_err(matrix_sdk::Error::from)?;
    }
    Ok((count, true))
}

/// Whoever starts over deletes the backup, and a new recovery key makes a new one. What only the server has comes
/// first. If there can be such keys, it fails once, and while they're on their way for some minutes more. After that it
/// goes on without: the server could keep somebody from a new key for ever otherwise, and whoever has the old one would
/// read on.
async fn bring_what_is_left(client: &Client) -> Result<()> {
    const LONGEST: Duration = Duration::from_secs(12 * 60);
    static FAILED: std::sync::Mutex<Option<(matrix_sdk::ruma::OwnedUserId, Instant)>> =
        std::sync::Mutex::new(None);
    let own = client.user_id().expect("signed in").to_owned();
    let before = FAILED.lock().expect("not poisoned").clone();
    let since = before.filter(|(whose, _)| *whose == own).map(|(_, at)| at);
    // It goes on here after that, and the next try waits for the same answer.
    let all = client.clone();
    let mut coming = tokio::spawn(async move { whole_backup(&all).await });
    let came = tokio::time::timeout(Duration::from_secs(90), &mut coming).await;
    let (why, is_coming) = match came {
        // Another device is still filling it, or the server didn't give all.
        Ok(Ok(Ok((_, false)))) => ("more of it is still to come".to_owned(), false),
        Ok(Ok(Ok((_, true)))) => {
            *FAILED.lock().expect("not poisoned") = None;
            return Ok(());
        }
        // Another device may have deleted that version.
        Ok(Ok(Err(error))) if error.is_deleted() => return Ok(()),
        Ok(Ok(Err(error))) => (error.to_string(), false),
        Ok(Err(error)) => (error.to_string(), false),
        Err(_) => ("it takes long".to_owned(), true),
    };
    tracing::warn!("The backup doesn't come before it goes: {why}");
    if is_history_here(client).await.unwrap_or(true) {
        return Ok(());
    }
    if since.is_some_and(|since| !is_coming || since.elapsed() > LONGEST) {
        return Ok(());
    }
    let since = since.unwrap_or_else(Instant::now);
    *FAILED.lock().expect("not poisoned") = Some((own, since));
    Err(Error::new(
        "older_messages",
        match is_coming {
            true => {
                "Your older messages are still on their way to this device, and they’re lost if you go on now. Try again in a few minutes. After a quarter of an hour it goes on without them."
            }
            false => {
                "Your older messages aren’t on this device yet, and they’re lost if you go on now. Try again in a moment. The second time it goes on without them."
            }
        },
    ))
}

/// Recovery keys that open nothing any more, or too little: the server was put back to a copy from before the newest one.
const RECOVERY_LOST: &[u8] = b"nacre.recovery.lost";
/// All that this device has seen in use, the newest one last.
const RECOVERY_KNOWN: &[u8] = b"nacre.recovery.known";
/// This device signed in once more. Which one was in use here before that, and when the server was last there.
const RECOVERY_LOOK: &[u8] = b"nacre.recovery.look";

async fn some_recoveries(client: &Client, which: &[u8]) -> Result<Vec<String>> {
    let saved = client.state_store().get_custom_value(which).await?;
    let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
    Ok(saved.unwrap_or_default())
}

/// Before the new sign-in is saved, so that it's looked at also if the app ends right after that.
pub(crate) async fn note_to_look_for_recovery(client: &Client, seen: u64) -> Result<()> {
    if let Some(here) = recovery_in_use(client).await {
        // One that is seen later can be from after the copy, and then it's the right one.
        is_recovery_lost(client).await;
        let known = some_recoveries(client, RECOVERY_KNOWN).await?;
        let look = serde_json::to_vec(&(here, seen, known))?;
        let store = client.state_store();
        store.set_custom_value(RECOVERY_LOOK, look).await?;
    }
    Ok(())
}

/// The server may have been put back to a copy. It can have another recovery key now than the one that the user wrote down
/// last, or none. What this device knows of it stays as it was, and nobody would say so. Returns whether that is so.
pub(crate) async fn look_for_lost_recovery(client: &Client) -> Result<bool> {
    let store = client.state_store();
    let Some(look) = store.get_custom_value(RECOVERY_LOOK).await? else {
        return Ok(false);
    };
    let (here, seen, known): (String, u64, Vec<String>) = serde_json::from_slice(&look)?;
    let offline = || Error::new("offline", "The server can’t be reached.");
    let was_put_back = crate::account::was_put_back_since(&client.homeserver(), seen).await;
    let mut lost = Vec::new();
    if was_put_back.ok_or_else(offline)? {
        let there = client.encryption().secret_storage();
        let there = there.fetch_default_key_id().await?;
        let there = there.and_then(|content| content.deserialize().ok());
        let there = there.map(|content| content.key_id);
        lost = lost_recoveries(here, there, &known);
    }
    if !lost.is_empty() {
        let lost = serde_json::to_vec(&lost)?;
        store.set_custom_value(RECOVERY_LOST, lost).await?;
    }
    store.remove_custom_value(RECOVERY_LOOK).await?;
    Ok(!lost.is_empty())
}

/// One that this device has never seen was made while it was away, and that is the one on paper.
fn lost_recoveries(here: String, there: Option<String>, known: &[String]) -> Vec<String> {
    match there {
        None => vec![here],
        Some(there) if there != here && known.contains(&there) => vec![here, there],
        Some(_) => vec![],
    }
}

/// Whether the one in use is one of those. Each new one has another name.
async fn is_recovery_lost(client: &Client) -> bool {
    let Some(now) = recovery_in_use(client).await else {
        return false;
    };
    // If they can't be read, they aren't written over.
    if let Ok(mut known) = some_recoveries(client, RECOVERY_KNOWN).await
        && !known.contains(&now)
    {
        known.push(now.clone());
        known.drain(..known.len().saturating_sub(20));
        let store = client.state_store();
        if let Ok(known) = serde_json::to_vec(&known)
            && let Err(error) = store.set_custom_value(RECOVERY_KNOWN, known).await
        {
            tracing::warn!("Which recovery key is in use isn't noted: {error}");
        }
    }
    let lost = some_recoveries(client, RECOVERY_LOST).await;
    lost.is_ok_and(|lost| lost.contains(&now))
}

/// The name of the recovery key that the account has, as far as this device knows.
async fn recovery_in_use(client: &Client) -> Option<String> {
    let account = client.account();
    let content = account.account_data::<SecretStorageDefaultKeyEventContent>();
    let content = content.await.ok().flatten()?;
    content.deserialize().ok().map(|content| content.key_id)
}

#[derive(Deserialize)]
struct Kept {
    recovery_key: String,
    /// Typed or pasted by the person, so it can be another one. Otherwise it's what the app has shown.
    #[serde(default)]
    from_copy: bool,
}

#[derive(Default, Deserialize)]
struct New {
    /// The old recovery key is lost, and with it what only the backup has.
    #[serde(default)]
    without_old: bool,
}

impl Engine {
    pub(crate) async fn trust_command(&self, command: &str, args: Value) -> Result<Option<Value>> {
        let active = self.active().await?;
        let client = &active.client;
        let encryption = client.encryption();
        Ok(match command {
            "trust.protection" => Some(json!(self.protection(client).await?)),
            // The server showed no identity of this account. Maybe it does now.
            "trust.look_again" => {
                let user = client.user_id().expect("signed in");
                encryption.request_user_identity(user).await?;
                let state = self.state().await?;
                self.emit("app.state", &state);
                Some(state)
            }
            // Makes a new recovery key and a new key for the backup. The older ones open nothing that this user writes from
            // then on, not even on a server that kept what they opened. The others go on with their keys for up to a day,
            // or a hundred messages.
            "trust.create_recovery" => {
                let New { without_old } = parse(args)?;
                // While a new identity is still on its way to the server, the interface may already
                // ask for the key. This device counts as approved, and the person as proven, after that.
                let _turn = active.backup.lock().await;
                self.must_be_approved(client).await?;
                // Someone who finds the app open can't take the account's key with them.
                // Whether there is one, only this device can say for sure.
                let has_one = encryption.symmetric_backup().key().await?.is_some()
                    // After starting over the account names none, and the next one is as good as the first.
                    || encryption.has_unfinished_cross_signing_reset().await?
                    || encryption.secret_storage().is_enabled().await?;
                // The one that is there can also be from a try that broke off, on a bad line.
                let unseen = Unseen::load(client).await.filter(|one| one.first);
                let first = match unseen {
                    _ if !has_one => true,
                    // Another device can have made one since that somebody has seen.
                    Some(one) => recovery_before(client)
                        .await?
                        .iter()
                        .all(|key| one.before.contains(key) || one.made.as_ref() == Some(key)),
                    None => false,
                };
                if !first {
                    self.must_be_proven()?;
                }
                let backup = encryption.symmetric_backup();
                // Only the present recovery key opens that backup, and this would write over it.
                if !without_old
                    && !first
                    && !backup.is_enabled().await?
                    && encryption.secret_storage().is_enabled().await?
                    && backup.server_backup().await?.is_some()
                    && !backup.was_just_begun().await?
                {
                    return Err(Error::new(
                        "old_backup",
                        "Older messages are in a backup that this device can’t open yet.",
                    ));
                }
                let is_whole = async || {
                    let status = encryption.cross_signing_status().await;
                    status.is_some_and(|status| status.is_complete())
                };
                let missing = || {
                    Error::new(
                        "try_again",
                        "This device doesn’t have all keys of your account yet. Open Nacre on another of your devices, then try again.",
                    )
                };
                // A key that brings back less than the one before is none.
                if !is_whole().await {
                    return Err(missing());
                }
                // The old recovery key still works if this fails.
                bring_what_is_left(client).await?;
                backup.prepare_renewal().await?;
                if !is_whole().await {
                    return Err(missing());
                }
                // From here on it doesn't, and nobody has seen the new one until the interface says
                // so. If the app ends before that, it asks for another one.
                // Its name is noted first: the server can have it while only the answer gets lost.
                let new = SecretStorageKey::new();
                let unseen = Unseen {
                    before: recovery_before(client).await?,
                    made: Some(new.key_id().to_owned()),
                    first,
                };
                unseen.save(client).await?;
                let store = encryption
                    .secret_storage()
                    .create_secret_store()
                    .with_key(&new)
                    .await
                    .map_err(secret_storage)?;
                store.export_secrets().await.map_err(secret_storage)?;
                // The server can have shown another identity just now, and then this device has no keys of its own.
                if !is_whole().await {
                    return Err(missing());
                }
                // This could have taken long, and another device has made one meanwhile. It would open everything but the
                // backup then.
                let there = encryption.secret_storage().fetch_default_key_id().await;
                let there = there?.and_then(|there| there.deserialize().ok());
                if there.is_some_and(|there| there.key_id != new.key_id()) {
                    return Err(Error::new(
                        "try_again",
                        "Another of your devices has just made a recovery key. Keep that one, or try again.",
                    ));
                }
                begin_new_keys_if_due(client).await;
                backup.renew(&store).await.map_err(secret_storage)?;
                begin_new_keys_if_due(client).await;
                // Whoever sent one before this doesn't take the backup over later on.
                forget_waiting_keys(client).await?;
                self.share_backup_key(client).await;
                // The old backup goes when the new one holds everything. If that doesn't work
                // out now, `watch_trust` goes on with it.
                if let Err(error) = backup.upload().await {
                    tracing::warn!("The new backup isn't complete yet: {error}");
                    active.backup_behind.notify_one();
                }
                let key = store.secret_storage_key();
                self.not_proven_any_more();
                if let Err(error) = encryption.forget_cross_signing_reset().await {
                    tracing::warn!("The new identity still counts as unfinished: {error}");
                }
                // From here on nothing may stand between this key and the user.
                if let Ok(state) = self.state().await {
                    self.emit("app.state", state);
                }
                Some(json!({ "recovery_key": key }))
            }
            // The user has the new recovery key. Another of their devices may have made one
            // meanwhile, so it's tried once before it counts.
            "trust.recovery_kept" => {
                let Kept {
                    recovery_key,
                    from_copy,
                } = parse(args)?;
                let opened = in_time(
                    encryption
                        .secret_storage()
                        .open_secret_store(&only_the_key(&recovery_key)),
                )
                .await?;
                let store = client.state_store();
                let opened = match opened {
                    Ok(opened) => opened,
                    Err(SecretStorageError::Sdk(error)) => return Err(error.into()),
                    Err(error) if from_copy => return Err(not_unlocked(error, &recovery_key)),
                    // The device that made the newer one sees to it that the user has that. But it's the
                    // server that says so, and nobody should throw away a key on its word.
                    Err(_) => {
                        store
                            .remove_custom_value(NEW_RECOVERY)
                            .await
                            .map_err(matrix_sdk::Error::from)?;
                        self.emit("app.state", self.state().await?);
                        return Err(Error::new(
                            "newer_recovery_key",
                            "The server shows a newer recovery key. If another of your devices just made one, keep that one. If not, keep this one, and make a new one in the settings.",
                        ));
                    }
                };
                // Another device can send a newer one right now. Going back to this one would give that one up. Whoever
                // uploads holds it for a while.
                let turn = in_time(active.backup.lock()).await?;
                let complete = async {
                    // While two devices write at once, one's secrets replace the other's.
                    for name in [
                        SecretName::CrossSigningMasterKey,
                        SecretName::CrossSigningSelfSigningKey,
                        SecretName::CrossSigningUserSigningKey,
                    ] {
                        if opened
                            .get_secret(name)
                            .await
                            .map_err(BackupError::from)?
                            .is_none()
                        {
                            return Ok(false);
                        }
                    }
                    encryption.symmetric_backup().enable_from(&opened).await
                };
                match in_long_time(complete).await?.map_err(Error::from) {
                    Ok(true) => (),
                    Err(error) if error.is_for_now() => return Err(error),
                    _ => {
                        return Err(Error::new(
                            "recovery",
                            "This recovery key doesn’t open everything, because another of your devices made one at the same moment. Make a new one.",
                        ));
                    }
                }
                store
                    .remove_custom_value(NEW_RECOVERY)
                    .await
                    .map_err(matrix_sdk::Error::from)?;
                begin_new_keys_if_due(client).await;
                drop(turn);
                let state = self.state().await?;
                self.emit("app.state", &state);
                Some(state)
            }
            // Only a page that somebody looks at says so.
            "trust.heard_nobody_tells" => {
                crate::own::note_told(client).await?;
                done()
            }
            // Approves this device and brings the history back.
            "trust.unlock_recovery" => {
                let Unlock { recovery_key } = parse(args)?;
                let storage = encryption.secret_storage();
                let store = in_time(storage.open_secret_store(&only_the_key(&recovery_key)))
                    .await?
                    .map_err(|error| not_unlocked(error, &recovery_key))?;
                let _turn = active.backup.lock().await;
                let backup = encryption.symmetric_backup();
                // First of all, since nobody asks for the recovery key again once the device is
                // approved. Without the backup's key the older messages would stay closed.
                let was_there = !matches!(in_time(backup.server_backup()).await, Ok(Ok(None)));
                let enabled = in_time(backup.enable_from(&store)).await?;
                let has_backup = match enabled.map_err(Error::from) {
                    Ok(has_backup) => has_backup,
                    // It may work with the next try, so this one doesn't count.
                    Err(error) if error.is_for_now() => return Err(error),
                    Err(error) => {
                        // The device is approved all the same.
                        tracing::warn!("The backup can't be used: {}", error.message);
                        false
                    }
                };
                // Is there one that stays closed? Then the person hears of it.
                let locked =
                    !has_backup && !matches!(in_time(backup.server_backup()).await, Ok(Ok(None)));
                in_long_time(store.import_secrets())
                    .await?
                    .map_err(|error| not_unlocked(error, &recovery_key))?;
                // The server hands over one key after the other, and could keep one to itself.
                let keys = encryption.cross_signing_status().await;
                if !keys.as_ref().is_some_and(|keys| keys.has_self_signing) {
                    return Err(kept_back());
                }
                let is_whole = keys.is_some_and(|keys| keys.is_complete());
                in_time(self.see_own_approval(client)).await??;
                // On a slow line it takes minutes. It goes on by itself then, and the chats can be used.
                let (say, restoring) = tokio::sync::oneshot::channel();
                if has_backup {
                    let client = client.clone();
                    active.spawn(async move {
                        let _ = say.send(whole_backup(&client).await);
                    });
                } else {
                    let _ = say.send(Ok((0, true)));
                }
                let mut came = has_backup && was_there;
                let mut on_its_way = false;
                let restored = match timeout(Duration::from_secs(15), restoring).await {
                    Ok(Ok(Ok((count, _)))) => count,
                    // It's tried again, see `bring_history`.
                    Ok(Ok(Err(error))) => {
                        tracing::warn!("The backup didn't come: {error}");
                        came = false;
                        0
                    }
                    Ok(Err(_)) | Err(_) => {
                        tracing::warn!("The backup is still on its way");
                        on_its_way = true;
                        0
                    }
                };
                if has_backup {
                    self.bring_history(&active);
                }
                begin_new_keys_if_due(client).await;
                // This one works, whatever became of a new one.
                let _ = client.state_store().remove_custom_value(NEW_RECOVERY).await;
                self.emit("app.state", self.state().await?);
                Some(json!({
                    "restored": restored,
                    "locked": locked,
                    "came": came,
                    "on_its_way": on_its_way,
                    "backup": has_backup,
                    "whole": is_whole,
                }))
            }
            // Someone lost their recovery key and every approved device. They get
            // a new identity, and can't read what was written before. Everyone
            // they write with is told, because it could be someone else.
            "trust.start_over" => {
                #[derive(Deserialize)]
                struct StartOver {
                    password: String,
                    /// Only for a device that isn't approved. It can be by the time it's its turn: the
                    /// recovery key worked after all, or another device said yes.
                    #[serde(default)]
                    only_unapproved: bool,
                }
                let StartOver {
                    password,
                    only_unapproved,
                } = parse(args)?;
                {
                    let _turn = active.backup.lock().await;
                    if only_unapproved && self.protection(client).await?.device_approved {
                        self.emit("app.state", self.state().await?);
                        return Err(Error::new(
                            "approved",
                            "This device is approved now. Nothing had to start over.",
                        ));
                    }
                    let begins = self.closed_so_far();
                    if let Err(error) = self.start_over(client, &password).await {
                        // The server may have the new identity all the same.
                        if error.code != "wrong_password" {
                            // What failed says nothing about the password.
                            let proven = account::check_password(client, &password).await;
                            self.go_on_starting_over(&active, proven.is_ok().then_some(begins));
                        }
                        return Err(error);
                    }
                }
                // Nobody there takes keys from a new identity before they were asked, and nobody
                // gives it any: the call would go on without a sound, with the microphone on.
                let (engine, account) = (self.clone(), active.clone());
                tokio::spawn(async move { engine.leave_call(&account).await });
                self.emit("app.state", self.state().await?);
                done()
            }
            "trust.devices" => {
                let user = client.user_id().expect("signed in");
                let known = encryption.get_user_devices(user).await?;
                let added = crate::devices::added(client).await?;
                let listed = client.devices().await?.devices;
                // An approved device gets keys whether the server lists it here or not.
                let is_listed =
                    |device: &Device| listed.iter().any(|one| one.device_id == device.device_id());
                let mut hidden = own_other_devices(client).await?;
                // One that was signed out a moment ago isn't hidden. Only this device hasn't heard.
                if !hidden.iter().all(is_listed) {
                    encryption.request_user_identity(user).await?;
                    let now = own_other_devices(client).await?;
                    let is_there = |device: &Device| {
                        now.iter().any(|one| one.device_id() == device.device_id())
                    };
                    hidden.retain(|device| !is_there(device));
                    if !hidden.is_empty() {
                        crate::devices::are_gone(&active, &hidden).await?;
                    }
                    hidden = now;
                }
                hidden.retain(|device| !is_listed(device));
                let hidden: Vec<_> = hidden
                    .into_iter()
                    .map(|device| {
                        json!({
                            "id": device.device_id(),
                            "name": device.display_name().map(tidy),
                            "last_seen": null,
                            "this": false,
                            "approved": true,
                            "certificate": device.has_certificate(),
                            "added": added(&device),
                            "mark": crate::devices::mark(&device),
                            "code": crate::devices::code(&crate::devices::mark(&device)),
                        })
                    })
                    .collect();
                let devices: Vec<_> = listed
                    .into_iter()
                    .map(|device| {
                        let keys = known.get(&device.device_id);
                        json!({
                            "id": device.device_id,
                            "name": device.display_name.as_deref().map(tidy),
                            "last_seen": device.last_seen_ts.map(|at| crate::disappearing::sane(at.get().into())),
                            "this": Some(&*device.device_id) == client.device_id(),
                            "approved": keys.as_ref().is_some_and(|keys| keys.is_cross_signed_by_owner()),
                            "certificate": keys.as_ref().is_some_and(|keys| keys.has_certificate()),
                            "added": keys.as_ref().and_then(&added),
                            "mark": keys.as_ref().map(crate::devices::mark),
                            "code": keys.as_ref().map(crate::devices::mark).as_deref().map(crate::devices::code),
                        })
                    })
                    .chain(hidden)
                    .collect();
                Some(json!({ "devices": devices }))
            }
            // "It was me", about what `new_devices` of the state shows.
            "trust.know_sign_ins" => {
                #[derive(Deserialize)]
                struct Answer {
                    devices: BTreeSet<OwnedDeviceId>,
                    mine: bool,
                }
                let Answer { devices, mine } = parse(args)?;
                crate::sign_ins::answer(&active, &devices, mine).await?;
                self.emit("app.state", self.state().await?);
                done()
            }
            "trust.strange_device" => {
                #[derive(Deserialize)]
                struct Strange {
                    device: String,
                }
                let Strange { device } = parse(args)?;
                crate::devices::is_strange(&active, &device).await?;
                self.emit("app.state", self.state().await?);
                done()
            }
            "trust.know_devices" => {
                #[derive(Deserialize)]
                struct Mine {
                    devices: BTreeSet<String>,
                }
                let Mine { devices } = parse(args)?;
                crate::devices::are_known(&active, &devices).await?;
                // If the backup counts again.
                self.bring_history(&active);
                crate::senders::look();
                // What it said until now counted for nothing, and it has told it only once.
                let since = crate::disappearing::now().saturating_sub(33 * 24 * 60 * 60 * 1000);
                crate::own::note_absence(&active.client, since).await?;
                self.emit("app.state", self.state().await?);
                let (engine, account) = (self.clone(), Arc::downgrade(&active));
                active.spawn(async move {
                    let Some(account) = crate::devices::tell_known(&account).await else {
                        return;
                    };
                    // Now, and not with the next look at the server, which can be an hour away.
                    match crate::own::ask_what_happened(&account.client).await {
                        Ok(true) => engine.emit("trust.nobody_tells", json!({})),
                        Ok(false) => (),
                        Err(error) => {
                            tracing::info!("It's asked later what it has to say: {error}");
                        }
                    }
                    // They may have missed the key of a new backup until now.
                    engine.share_backup_key(&account.client).await;
                    // Or this device has one from them that waited for this.
                    if let Err(error) = engine.use_new_backup_key(&account).await {
                        tracing::warn!("Didn't use a key for the backup: {error}");
                    }
                });
                done()
            }
            "trust.rename_device" => {
                let DeviceArg { device, name, .. } = parse(args)?;
                client
                    .rename_device(&device, name.as_deref().unwrap_or_default().trim())
                    .await?;
                done()
            }
            "trust.remove_device" => {
                let DeviceArg {
                    device, password, ..
                } = parse(args)?;
                let ids = [device.clone()];
                let remove = self.remove_device(client, device, password);
                crate::devices::remove(&active, &ids, remove).await?;
                // Nobody has to ask about it any more.
                let ids = BTreeSet::from(ids);
                match crate::sign_ins::answer(&active, &ids, false).await {
                    Ok(()) => self.look_who_signed_in(&active).await,
                    Err(error) => tracing::info!("It can be asked about once more: {error}"),
                }
                // It knew the key of the backup.
                if let Ok(state) = self.state().await {
                    self.emit("app.state", state);
                }
                done()
            }
            "trust.contact" => {
                let UserArg { user } = parse(args)?;
                let identity = newest_identity(client, &user).await?;
                let keys = Keys::of(client, &user).await?;
                let different = differs(client, &user).await?;
                let verified =
                    identity.as_ref().is_some_and(UserIdentity::is_verified) && !different;
                Some(json!({
                    "user_id": user,
                    "known": identity.is_some(),
                    "keys": keys,
                    "verified": verified && !keys.is_some_and(Keys::stop_sending),
                    "different": different,
                    // Somebody else can have held this device meanwhile, and "compared" with somebody of their own.
                    "confirmed_at": identity
                        .as_ref()
                        .and_then(UserIdentity::known_since)
                        .and_then(|(_, since, checked)| checked.then_some(since)),
                    "compared_before": identity
                        .as_ref()
                        .is_some_and(UserIdentity::was_verified_without_ml_dsa),
                    "changed": match &identity {
                        Some(identity) => identity.has_verification_violation()
                            || self.identity_changed(client, &user).await?,
                        None => false,
                    },
                }))
            }
            "trust.changed" => {
                #[derive(Deserialize)]
                struct RoomArg {
                    room: matrix_sdk::ruma::OwnedRoomId,
                }
                let RoomArg { room } = parse(args)?;
                let room = self.room(&active, &room)?;
                let mut people = Vec::new();
                let members = crate::rooms::members_to_look_at(&room).await?;
                for user in self.changed_identities(&room, members).await? {
                    let identity = encryption.get_user_identity(&user).await?;
                    // Before its first certificate comes, an identity is named by this key alone. That's
                    // still the one that the user was told about.
                    let master = identity.as_ref().and_then(|identity| {
                        Some(identity.master_key().get_first_key()?.to_base64())
                    });
                    let identity = identity.as_ref().and_then(UserIdentity::name);
                    let told = match told(client, &user).await? {
                        Some(told) if Some(&told) != master.as_ref() => Some(told),
                        _ => {
                            if let Some(identity) = &identity {
                                remember_told(client, &user, identity).await?;
                            }
                            identity.clone()
                        }
                    };
                    people.push(json!({
                        "user": user, "identity": identity, "again": told != identity,
                        // It didn't change here. The others in the group know somebody else, or another
                        // device of this user does.
                        "otherwise": !self.identity_changed(client, &user).await?
                            || crate::let_in::is_told_otherwise(client, &user).await?,
                        "own_device": crate::own::load(client).await?.contains_key(&user),
                    }));
                }
                Some(json!({ "people": people }))
            }
            // It changed again, and the user goes and asks about the one that `trust.changed` shows now.
            "trust.ask_again" => {
                let Shown { user, identity } = parse(args)?;
                remember_told(client, &user, &identity).await?;
                self.emit("trust.identities", json!({ "people": [user] }));
                done()
            }
            // The user looked at a changed identity and wants to go on. `identity` is what
            // `trust.changed` said about it, so that nothing newer gets accepted with it.
            "trust.accept_identity" => {
                let Shown { user, identity } = parse(args)?;
                let shown = encryption
                    .get_user_identity(&user)
                    .await?
                    .ok_or_else(|| Error::not_found("person"))?;
                // First, or the app could end between the two, and the others in a group would go on to know
                // somebody else.
                if shown.name().as_ref() == Some(&identity) {
                    crate::let_in::accept_identity(client, &user, &identity).await?;
                }
                // So whom they let in stays. Not on a device that others know better than: there the one from
                // before can have been somebody else whom the server showed it.
                let is_the_same = !crate::own::is_new(client).await?;
                let accepted = shown.pin_if_shown(&identity, is_the_same).await?;
                if accepted {
                    if let Err(error) = crate::own::note_about(client, &user).await {
                        tracing::warn!("The other devices may not hear of a new identity: {error}");
                    }
                    forget_told(client, &user).await;
                    // Whoever said it wants to go on writing, and doesn't wait for the server.
                    let (engine, account) = (self.clone(), Arc::downgrade(&active));
                    let user = user.clone();
                    active.spawn(async move {
                        let Some(active) = account.upgrade() else {
                            return;
                        };
                        engine.send_refused(&active, Some(&user)).await;
                        if let Err(error) = crate::let_in::tell_about(&active.client, &user).await {
                            tracing::warn!("The groups don't know a new identity yet: {error}");
                        }
                        drop(active);
                        tell_own_devices(&account, &user).await;
                    });
                }
                self.emit("trust.identities", json!({ "people": [user] }));
                if !accepted {
                    return Err(Error::new(
                        "changed_again",
                        "The security identity changed again. Ask them once more before you go on.",
                    ));
                }
                done()
            }
            "trust.verify" => {
                let Start { user, device } = parse(args)?;
                let methods = vec![VerificationMethod::SasV1];
                let own = client.user_id().expect("signed in").to_owned();
                let user = user.unwrap_or_else(|| own.clone());
                let identity = newest_identity(client, &user).await?;
                let identity = identity.ok_or_else(|| {
                    if user == own {
                        Error::new("nobody_there", ALONE)
                    } else {
                        Error::not_found("person")
                    }
                })?;
                if user != own
                    && let Some(why) = crate::rooms::is_in_no_chat_with(client, &user).await
                {
                    return Err(Error::new("not_there_yet", why));
                }
                if user != own && Keys::of(client, &user).await?.is_some() {
                    return Err(Error::new(
                        "update_first",
                        "Update both apps first, then compare.",
                    ));
                }
                // Pressed twice, or once more while nothing showed yet. A second question would end
                // the first one.
                let mut asked = ASKING.lock().await;
                let is_the_last = |id: &str| {
                    asked
                        .as_ref()
                        .is_some_and(|last| *last == (id.to_owned(), device.clone()))
                };
                let flows = active.verifications.lock().await.clone();
                for (id, flow) in flows {
                    // They said that the pictures match, and closed the window. It waits for the other one.
                    if let Flow::Sas(sas) = &flow
                        && user != own
                        && sas.other_user_id() == user
                        && matches!(sas.state(), SasState::Confirmed)
                    {
                        self.emit(
                            "trust.verification",
                            json!({
                                "flow": id, "user": user, "own_device": false, "incoming": false,
                                "step": "confirmed",
                            }),
                        );
                        return Ok(Some(json!({ "flow": id })));
                    }
                    let Flow::Request(request) = flow else {
                        continue;
                    };
                    if request.other_user_id() != user {
                        continue;
                    }
                    match request.state() {
                        VerificationRequestState::Created { .. }
                            if user != own || is_the_last(&id) =>
                        {
                            // The page that showed it can have gone meanwhile.
                            self.emit(
                                "trust.verification",
                                json!({
                                    "flow": id,
                                    "user": user,
                                    "own_device": request.is_self_verification(),
                                    "incoming": false,
                                    "step": "waiting",
                                }),
                            );
                        }
                        // They have asked already, so this is a yes.
                        VerificationRequestState::Requested { .. } if user != own => {
                            accept(&request).await?;
                        }
                        _ => continue,
                    }
                    return Ok(Some(json!({ "flow": id })));
                }
                // It would wait for ten minutes for an answer that nobody can give.
                let nobody = || {
                    Error::new(
                        "nobody_there",
                        if user == own {
                            ALONE
                        } else {
                            "They aren’t signed in anywhere right now. Try again later."
                        },
                    )
                };
                if device.is_none() {
                    let theirs = encryption.get_user_devices(&user).await?;
                    let mut theirs = theirs.devices();
                    if !theirs.any(|device| {
                        device.is_cross_signed_by_owner()
                            && !(user == own && Some(device.device_id()) == client.device_id())
                    }) {
                        return Err(nobody());
                    }
                }
                let request = match device.clone().filter(|_| user == own) {
                    Some(device) => {
                        let device = encryption.get_device(&own, &device).await?;
                        // The server lists it as soon as it has signed in, and its keys come after that.
                        let device = device.ok_or_else(|| {
                            Error::new("not_found", "This device hasn’t sent its keys yet. Open Nacre there with a connection, and try again.")
                        })?;
                        device.request_verification_with_methods(methods).await?
                    }
                    None => identity.request_verification_to_devices(methods).await?,
                };
                let flow = self.follow_request(&active, request).await;
                *asked = Some((flow.clone(), device));
                Some(json!({ "flow": flow }))
            }
            "trust.verify_accept" => {
                let FlowArg { flow } = parse(args)?;
                if let Flow::Request(request) = self.flow(&active, &flow).await? {
                    // A device that was approved a moment ago may not be known as such here yet, and
                    // then its app would be taken for one that's too old.
                    let newest = encryption.request_user_identity(request.other_user_id());
                    let _ = timeout(Duration::from_secs(4), newest).await;
                    accept(&request).await?;
                }
                done()
            }
            "trust.verify_match" => {
                let FlowArg { flow } = parse(args)?;
                let Flow::Sas(sas) = self.flow(&active, &flow).await? else {
                    return Err(Error::not_found("check"));
                };
                // It counts as said here, and a second press would say nothing any more.
                if let Err(error) = sas.confirm().await {
                    UNSENT.lock().expect("not poisoned").insert(flow);
                    let _ = sas.cancel().await;
                    return Err(error.into());
                }
                done()
            }
            "trust.verify_mismatch" => {
                let FlowArg { flow } = parse(args)?;
                let Flow::Sas(sas) = self.flow(&active, &flow).await? else {
                    return Err(Error::not_found("check"));
                };
                // Whether the other one hears of it or not.
                let noted = self.they_differ(client, sas.other_user_id()).await;
                sas.mismatch().await?;
                noted?;
                done()
            }
            "trust.verify_cancel" => {
                let FlowArg { flow } = parse(args)?;
                match self.flow(&active, &flow).await? {
                    Flow::Request(request) => request.cancel().await?,
                    Flow::Sas(sas) => sas.cancel().await?,
                }
                done()
            }
            _ => None,
        })
    }

    /// Whether the app ended before anyone saw the recovery key that it had made. If another device
    /// has made a newer one since, that one sees to it, and a third key would only make the second
    /// one worthless.
    async fn has_unseen_recovery(&self, client: &Client) -> bool {
        let store = client.state_store();
        let Some(unseen) = store.get_custom_value(NEW_RECOVERY).await.ok().flatten() else {
            return false;
        };
        let Ok(Unseen {
            before,
            made: Some(made),
            ..
        }) = serde_json::from_slice(&unseen)
        else {
            return true;
        };
        let Some(now) = recovery_in_use(client).await else {
            return true;
        };
        if now == made || before.contains(&now) {
            return true;
        }
        if store.remove_custom_value(NEW_RECOVERY).await.is_err() {
            return true;
        }
        self.emit("trust.recovery_elsewhere", json!({}));
        false
    }

    pub(crate) async fn tell_state(&self) {
        match self.state().await {
            Ok(state) => self.emit("app.state", state),
            Err(error) => tracing::warn!("The interface shows an older state: {error}"),
        }
    }

    pub(crate) async fn protection(&self, client: &Client) -> Result<Protection> {
        let encryption = client.encryption();
        let device = encryption.get_own_device().await?;
        let user = client.user_id().expect("signed in");
        let backup = encryption.symmetric_backup().is_enabled().await?;
        // The recovery key from before opens nothing of a new identity.
        let unfinished = encryption.has_unfinished_cross_signing_reset().await?;
        let unseen = self.has_unseen_recovery(client).await;
        let recovery = if unfinished || unseen || is_recovery_lost(client).await {
            Some(false)
        } else {
            // Without an answer: the backup is only set up together with a recovery key.
            has_recovery(client).await.or(backup.then_some(true))
        };
        let refused = self.0.identity_refused.load(Ordering::Relaxed);
        let mut identity = encryption.get_user_identity(user).await?.is_some();
        if !identity && !refused && !self.0.identity_asked.load(Ordering::Relaxed) {
            // The app was closed before the server had said whether there is one. Without its answer nobody
            // may tell this person that there is none, or they'd make a new one.
            let ask = timeout(
                Duration::from_secs(3),
                encryption.request_user_identity(user),
            );
            identity = match ask.await {
                Ok(Ok(found)) => {
                    self.0.identity_asked.store(true, Ordering::Relaxed);
                    found.is_some()
                }
                _ => {
                    self.0.page_unsure.store(true, Ordering::Relaxed);
                    true
                }
            };
        }
        if recovery.is_none() {
            self.0.page_unsure.store(true, Ordering::Relaxed);
        }
        let keys = encryption.cross_signing_status().await;
        Ok(Protection {
            identity: !refused && identity,
            device_approved: device.is_some_and(|device| device.is_cross_signed_by_owner())
                && keys
                    .as_ref()
                    .is_some_and(|keys| keys.has_master && keys.has_self_signing),
            keys_here: keys.is_some_and(|keys| keys.is_complete()),
            recovery: recovery.unwrap_or(false),
            recovery_known: recovery.is_some(),
            backup,
            backup_shared: encryption
                .symmetric_backup()
                .distrusted_key()
                .await?
                .is_some(),
            backup_late: self.0.backup_failed.load(Ordering::Relaxed) >= LATE,
            certificate_shown: !encryption
                .own_certificate_refused()
                .await
                .is_some_and(|refused| refused.get()),
            key_exchange: "X25519 with ML-KEM-1024, then ML-KEM-768 at every turn",
        })
    }

    /// Give the key of a new backup to the user's other approved devices. They
    /// would have none otherwise until they get the new recovery key.
    async fn share_backup_key(&self, client: &Client) {
        let encryption = client.encryption();
        let (Ok(Some(key)), Ok(mut devices), Ok(unheard)) = (
            encryption.symmetric_backup().key().await,
            devices_to_tell(client).await,
            crate::devices::unheard(client).await,
        ) else {
            return;
        };
        // Those get it once another one says that it knows them, see `give_backup_key`.
        devices.retain(|device| !unheard(&crate::devices::mark(device)));
        if devices.is_empty() {
            return;
        }
        if let Err(error) = send_backup_key(client, devices.iter().collect(), &key).await {
            tracing::warn!("The other devices didn't get the backup's key: {error}");
        }
    }

    /// Another device of ours made a new backup and sends its key.
    async fn receive_backup_key(
        &self,
        active: &Arc<Active>,
        message: ToDeviceMessage,
    ) -> Result<()> {
        let client = &active.client;
        let from = own_sender(client, &message)
            .await
            .ok_or_else(|| Error::bad_request("It isn’t from an approved device."))?;
        let BackupKey {
            key,
            over,
            made,
            with,
            mut out,
            out_since,
            out_here,
        } = message
            .raw
            .get_field("content")?
            .ok_or_else(|| Error::bad_request("It’s empty."))?;
        let given = SymmetricBackupKey::from_base64(&key)
            .map_err(|_| Error::bad_request("It isn’t a key."))?;
        // From before a newer one, and passed on late.
        let backup = client.encryption().symmetric_backup();
        if backup.is_over(&given).await? {
            return Err(Error::bad_request("That key counts no more."));
        }
        // No device says that about itself.
        out.remove(from.device_id());
        let from = crate::devices::mark(&from);
        {
            // It comes only once.
            let _turn = active.backup.lock().await;
            let mut all = waiting_keys(client).await?;
            all.retain(|one| one.from != from);
            all.push(WaitingKey {
                key,
                over,
                made,
                with,
                out,
                out_since,
                out_here,
                from,
                identity: own_fingerprint(client).await?,
            });
            let too_many = all.len().saturating_sub(MOST_WAIT);
            all.drain(..too_many);
            save_waiting_keys(client, &all).await?;
        }
        self.use_new_backup_key(active).await
    }

    /// Goes over to the key that another device sent, if there is one that isn't in use yet.
    /// Until that works, this device would go on with one that no longer counts.
    async fn use_new_backup_key(&self, active: &Arc<Active>) -> Result<()> {
        let client = &active.client;
        // First who was removed, or what such a one wrote into the backup from before goes into this one.
        let mut heard = BTreeSet::new();
        let unclear = crate::devices::unclear(client).await?;
        let user = client.user_id().expect("signed in");
        // An app from before didn't note that, or this one was closed right after it went over to another.
        begin_new_keys_if_due(client).await;
        for one in waiting_keys(client).await? {
            let id = crate::devices::id_in(&one.from);
            if one.out.is_empty() || unclear(&one.from) {
                continue;
            }
            if !crate::devices::is_out(client, user, id.into()).await {
                let (out, since) = (one.out.clone(), one.out_since.clone());
                let took = Box::pin(crate::devices::are_out(
                    active,
                    &one.from,
                    out,
                    since,
                    &one.out_here,
                ));
                if let Err(error) = took.await {
                    tracing::warn!("A key for the backup waits for who was removed: {error}");
                    continue;
                }
            }
            heard.insert((one.from.clone(), one.key.to_string()));
        }
        let _turn = active.backup.lock().await;
        let mut all = waiting_keys(client).await?;
        // Those that whoever sent them made come first.
        all.sort_by_key(|one| !one.made);
        let mut waiting: Vec<WaitingKey> = Vec::new();
        let mut result = Ok(());
        for one in all {
            // Or it has only just come. Whoever put it there looks again after this.
            if !one.out.is_empty() && !heard.contains(&(one.from.clone(), one.key.to_string())) {
                waiting.push(one);
                continue;
            }
            let is_any_made = waiting.iter().any(|one| one.made);
            let used = self.look_at_backup_key(active, &one, is_any_made).await;
            if used.as_ref().is_ok_and(|waits| !waits) {
                continue;
            }
            // Whatever went wrong, it's tried again later.
            waiting.push(one);
            result = used.map(|_| ()).and(result);
        }
        save_waiting_keys(client, &waiting).await?;
        result
    }

    /// Fetches what the backup holds, once for each backup, and goes on until it's here. Without that a
    /// new device would only get the keys of the messages that somebody looks at, and find nothing older.
    pub(crate) fn bring_history(&self, active: &Arc<Active>) {
        static FOR: std::sync::Mutex<Weak<Active>> = std::sync::Mutex::new(Weak::new());
        let account = Arc::downgrade(active);
        {
            let mut under_way = FOR.lock().expect("not poisoned");
            if under_way.ptr_eq(&account) {
                return;
            }
            *under_way = account.clone();
        }
        active.spawn(async move {
            for wait in [0, 7, 27, 57].into_iter().chain([300; 2]).chain([900; 40]) {
                tokio::time::sleep(Duration::from_secs(3)).await;
                // At once when the connection is back.
                let Some(mut state) = account.upgrade().map(|active| active.sync.state()) else {
                    break;
                };
                let back = async {
                    while let Some(now) = state.next().await {
                        if matches!(now, matrix_sdk_ui::sync_service::State::Running) {
                            return;
                        }
                    }
                    std::future::pending().await
                };
                let _ = tokio::time::timeout(Duration::from_secs(wait), back).await;
                let Some(active) = account.upgrade() else {
                    break;
                };
                match is_history_here(&active.client).await {
                    Ok(true) => break,
                    Ok(false) => (),
                    Err(_) => continue,
                }
                let backup = active.client.encryption().symmetric_backup();
                let Ok(version) = backup.version().await else {
                    continue;
                };
                if let Some(version) = &version
                    && matches!(is_being_filled(&active.client, version).await, Ok(true))
                {
                    continue;
                }
                match whole_backup(&active.client).await {
                    // It can have gone over to another one meanwhile, and then nothing of that is here.
                    Ok(_) if backup.version().await.is_ok_and(|now| now == version) => break,
                    Ok(_) => (),
                    Err(error) => tracing::info!("The backup didn't come yet: {error}"),
                }
            }
            let mut under_way = FOR.lock().expect("not poisoned");
            if under_way.ptr_eq(&account) {
                *under_way = Weak::new();
            }
        });
    }

    /// A recovery key was made here, and nobody has said that they kept it. They can have it all the same,
    /// if the app was closed or locked right after that.
    pub(crate) async fn made_recovery(&self, client: &Client) -> bool {
        let made = Unseen::load(client).await.and_then(|unseen| unseen.made);
        made.is_some() && made == recovery_in_use(client).await
    }

    /// Goes over to this one if that's possible now. Returns whether it goes on waiting.
    async fn look_at_backup_key(
        &self,
        active: &Arc<Active>,
        one: &WaitingKey,
        is_any_made: bool,
    ) -> Result<bool> {
        let client = &active.client;
        let Ok(key) = SymmetricBackupKey::from_base64(&one.key) else {
            return Ok(false);
        };
        // A lot can have happened since: that device was removed, or the user has started over because
        // somebody else had their keys.
        let id = crate::devices::id_in(&one.from);
        let user = client.user_id().expect("signed in");
        if own_fingerprint(client).await? != one.identity
            || crate::devices::is_out(client, user, id.into()).await
        {
            return Ok(false);
        }
        // It goes on waiting until the user has said that this device is theirs.
        if crate::devices::unclear(client).await?(&one.from) {
            return Ok(true);
        }
        let backup = client.encryption().symmetric_backup();
        let known = backup.key().await?;
        let own = client.device_id().map(ToString::to_string);
        let name = SymmetricBackup::name(&key);
        let who = [id.to_owned()].into_iter().chain(own);
        backup.note_who_has(&name, who).await?;
        backup.hear_who_has(&name, one.with.iter().cloned()).await?;
        crate::devices::distrust_what_they_have(client).await?;
        // A removed device could get its own key here through one that only passes it on: it made that
        // before it was removed, and gave it to another one. So it takes no other's place.
        // An app from before doesn't say that it made it.
        if !one.made && known.is_some() {
            if !crate::devices::who_is_out(client).await?.0.is_empty()
                || known.as_ref() == Some(&key)
            {
                return Ok(false);
            }
            // The backup here can be over a moment later, because that one is made anew.
            if backup.is_enabled().await? {
                return Ok(true);
            }
        }
        if !one.made && is_any_made {
            return Ok(true);
        }
        backup.note_given_up(&one.from, one.over.clone()).await?;
        if backup.is_enabled().await? && known.as_ref() == Some(&key) {
            return Ok(false);
        }
        // This device was still bringing what the one before had, or it's new itself.
        let has_gaps = match &known {
            Some(_) => !is_history_here(client).await?,
            None => one.made,
        };
        // Nothing was taken from the one before for a while.
        let skipped = backup.distrusted_key().await?.is_some();
        if has_gaps {
            note_that_its_filled(client).await?;
        }
        // Only if the server's backup was made with this key.
        match backup.go_over_to(&key).await {
            Err(error @ (BackupError::OtherKey | BackupError::GivenUp)) => {
                tracing::warn!("Can't use a key for the backup: {error}");
                // The server may show an old backup on purpose. If the key in use here is over, or there
                // is none, the new one goes on waiting, and nothing is closed with the old one.
                return Ok(!backup.is_enabled().await? && !backup.is_over(&key).await?);
            }
            used => used?,
        }
        // That one comes only with a recovery key. So another device of the new identity did the last step of
        // starting over, and nobody has to make one more here, which would make the other worthless.
        let is_finished = one.made
            && client
                .encryption()
                .has_unfinished_cross_signing_reset()
                .await?;
        if is_finished {
            client.encryption().forget_cross_signing_reset().await?;
        }
        // It was made because somebody may have the recovery key from before.
        begin_new_keys_if_due(client).await;
        if skipped {
            // The other device may still be filling it.
            let backup = backup.clone();
            active.spawn(async move {
                for wait in [10, 60, 600] {
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    if let Err(error) = backup.restore().await {
                        tracing::warn!("The new backup isn't read yet: {error}");
                    }
                }
            });
        }
        if known.as_ref() != Some(&key) {
            // This device was approved with pictures, or it had the key of the backup before. What
            // was written until now opens.
            // If that doesn't work out now, it mustn't end here: this key isn't looked at again.
            let came = whole_backup(client).await;
            if let Err(error) = &came {
                tracing::warn!("The backup comes later: {error}");
            }
            if came.is_err() || has_gaps {
                self.bring_history(active);
            }
        }
        if is_finished {
            self.emit("trust.recovery_elsewhere", json!({}));
        }
        backup.upload().await?;
        self.emit("app.state", self.state().await?);
        Ok(false)
    }

    /// The signature that approves this device goes through the server. Wait
    /// until it's back, so that the interface doesn't show the old state.
    async fn start_over(&self, client: &Client, password: &str) -> Result<()> {
        let begins = self.closed_so_far();
        // First, or whoever mistyped it would wait for the whole backup to hear of it.
        account::check_password(client, password).await?;
        bring_what_is_left(client).await?;
        // An earlier try may have got through without an answer. One more identity would alarm
        // everyone once more.
        if !client.encryption().resume_cross_signing_reset().await? {
            let made = self.new_identity(client, password).await;
            made.map_err(account::wrong_password)?;
        }
        self.0.identity_refused.store(false, Ordering::Relaxed);
        // The new recovery key comes next.
        self.was_proven(begins);
        self.leave_old_identity(client).await
    }

    async fn leave_old_identity(&self, client: &Client) -> Result<()> {
        // A server takes nothing of this from a device that nobody approved, and one that has just signed in may
        // have to sign itself once more for that.
        self.wait_for_own_approval(client).await?;
        forget_waiting_keys(client).await?;
        client.encryption().symmetric_backup().delete().await?;
        // The recovery key from before opens nothing of the new identity. Without this every other device would say that
        // there is one, also if this one is lost before the user has made the next.
        let nothing = Raw::new(&json!({}))?.cast_unchecked();
        let kind = "m.secret_storage.default_key".into();
        client.account().set_account_data_raw(kind, nothing).await?;
        begin_new_keys(client).await;
        // From here on what the server holds can be from another device that came after this.
        if let Some(identity) = own_fingerprint(client).await? {
            let store = client.state_store();
            store
                .set_custom_value(LEFT_FOR, identity.into_bytes())
                .await?;
        }
        self.go_on_as_approved(client).await;
        Ok(())
    }

    /// Whether everything from before the identity in use is gone already.
    async fn has_left_old_identity(client: &Client) -> Result<bool> {
        let left = client.state_store().get_custom_value(LEFT_FOR).await?;
        let now = own_fingerprint(client).await?.map(String::into_bytes);
        Ok(left.is_some() && left == now)
    }

    /// The answer to a new identity got lost, or the app ended before it came. If the server has
    /// it, this device goes on from there. Otherwise nobody could use it, not even its owner.
    fn go_on_starting_over(&self, active: &Arc<Active>, proven: Option<u64>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            // An upload that hangs somewhere can still get there a little later.
            let mut tries = 0;
            while tries < 40 {
                if tries > 0 {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                tries += 1;
                let Some(active) = account.upgrade() else {
                    return;
                };
                let _turn = active.backup.lock().await;
                let client = &active.client;
                let kept = client.encryption().has_kept_cross_signing_reset().await;
                if !kept.unwrap_or(false) {
                    return;
                }
                let resumed = match client.encryption().resume_cross_signing_reset().await {
                    // Once more would take away the recovery key that another device has made since.
                    Ok(true) if Self::has_left_old_identity(client).await.unwrap_or(false) => {
                        Ok(true)
                    }
                    Ok(true) => engine.leave_old_identity(client).await.map(|()| true),
                    result => result.map_err(Into::into),
                };
                match resumed {
                    Ok(true) => {
                        if let Some(begins) = proven {
                            engine.was_proven(begins);
                        }
                        if let Ok(state) = engine.state().await {
                            engine.emit("app.state", state);
                        }
                        return;
                    }
                    Ok(false) => (),
                    Err(error) => {
                        // That says nothing about what the server has.
                        tries = 1;
                        tracing::warn!("The new identity isn't in use yet: {error}");
                    }
                }
            }
        });
    }

    /// The app may have ended while the account was made, or the connection was gone. Then this
    /// device has an identity that the server never got, and nobody could read what it sends.
    fn complete_identity(&self, active: &Arc<Active>) {
        self.0.identity_refused.store(false, Ordering::Relaxed);
        self.0.identity_asked.store(false, Ordering::Relaxed);
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            let mut wait = Duration::from_secs(2);
            loop {
                let Some(active) = account.upgrade() else {
                    return;
                };
                let encryption = active.client.encryption();
                encryption.wait_for_e2ee_initialization_tasks().await;
                let failed = match encryption.complete_identity_on_server().await {
                    Ok(false) => match engine.look_at_first_page(&active.client).await {
                        Ok(false) => return,
                        Ok(true) => None,
                        Err(error) => Some(error),
                    },
                    Ok(true) => {
                        tracing::warn!("The server didn't have this identity yet");
                        None
                    }
                    // Some servers want the password for this. The user can make new keys.
                    Err(error) if error.as_uiaa_response().is_some() => {
                        engine.0.identity_refused.store(true, Ordering::Relaxed);
                        None
                    }
                    Err(error) => Some(error.into()),
                };
                if let Some(error) = failed {
                    tracing::warn!("Couldn't look at the own identity: {error}");
                    drop(active);
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(Duration::from_secs(300));
                    continue;
                }
                if let Ok(state) = engine.state().await {
                    engine.emit("app.state", state);
                }
                return;
            }
        });
    }

    /// With a slow line, or none, the app opens on the page that fits most people. Here it asks for as long
    /// as it takes, and says whether the answer can be another page.
    async fn look_at_first_page(&self, client: &Client) -> Result<bool> {
        // That the start has looked at all.
        self.protection(client).await?;
        if !self.0.page_unsure.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let encryption = client.encryption();
        let user = client.user_id().expect("signed in");
        if encryption.get_user_identity(user).await?.is_none() {
            encryption.request_user_identity(user).await?;
            self.0.identity_asked.store(true, Ordering::Relaxed);
        }
        if has_recovery(client).await.is_none() {
            return Err(Error::new("offline", "The server can’t be reached."));
        }
        self.0.page_unsure.store(false, Ordering::Relaxed);
        Ok(true)
    }

    /// This device can have become one of the user's just now, by the recovery key or by pictures.
    async fn go_on_if_approved(&self, active: &Active) {
        match self.protection(&active.client).await {
            Ok(protection) if protection.device_approved => {
                self.go_on_as_approved(&active.client).await
            }
            _ => (),
        }
    }

    async fn go_on_as_approved(&self, client: &Client) {
        // With another identity of ours, nobody is checked any more. That's no change of theirs.
        if let Err(error) = client.encryption().go_on_with_known_people().await {
            tracing::warn!("Contacts may look as if they had changed: {error}");
        }
        // Nobody can read any more what this user said in the groups as somebody else.
        if let Ok(active) = self.active().await {
            // And what the user had muted couldn't be read before.
            active.aside.notify_one();
            active.blocked.notify_one();
            // The server didn't take that from a device that nobody had approved.
            let here = client.clone();
            active.spawn(async move { Self::call_it_by_its_name(&here).await });
            if let Some(changed) = active.people_changed.get() {
                for room in client.joined_rooms() {
                    let _ = changed.send(room.room_id().to_owned());
                }
            }
        }
        // What was written here before waits for nothing else.
        client.send_queue().try_again_as_verified().await;
    }

    async fn see_own_approval(&self, client: &Client) -> Result<()> {
        self.wait_for_own_approval(client).await?;
        self.go_on_as_approved(client).await;
        Ok(())
    }

    async fn wait_for_own_approval(&self, client: &Client) -> Result<()> {
        let user = client.user_id().expect("signed in").to_owned();
        let encryption = client.encryption();
        for round in 1..=20 {
            encryption.request_user_identity(&user).await?;
            if self.protection(client).await?.device_approved {
                return Ok(());
            }
            // Right after signing in, the server may not have had the device's
            // keys yet. Then it dropped the signature.
            if round % 5 == 0
                && let Some(device) = encryption.get_own_device().await?
                && let Err(error) = device.verify().await
            {
                tracing::warn!("Couldn't sign this device again: {error}");
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(Error::new(
            "device_not_approved",
            "The server didn’t confirm this device yet. Try again.",
        ))
    }

    async fn must_be_approved(&self, client: &Client) -> Result<()> {
        if self.protection(client).await?.device_approved {
            return Ok(());
        }
        Err(Error::new(
            "device_not_approved",
            "Approve this device first.",
        ))
    }

    pub(crate) async fn identity_changed(
        &self,
        client: &Client,
        user: &matrix_sdk::ruma::UserId,
    ) -> Result<bool> {
        let identity = client.encryption().get_user_identity(user).await?;
        Ok(identity.is_some_and(|identity| identity.needs_approval()))
    }

    /// The people in a chat whose identity changed and wasn't accepted yet, or whom others in it know
    /// as somebody else.
    pub(crate) async fn changed_identities(
        &self,
        room: &Room,
        members: Vec<RoomMember>,
    ) -> Result<Vec<OwnedUserId>> {
        let users = members.iter().map(|member| member.user_id().to_owned());
        let mut changed = crate::let_in::known_otherwise(room, users.collect()).await?;
        for member in members {
            if member.user_id() != room.own_user_id()
                && !changed.iter().any(|user| user == member.user_id())
                && self
                    .identity_changed(&room.client(), member.user_id())
                    .await?
            {
                changed.push(member.user_id().to_owned());
            }
        }
        Ok(changed)
    }

    async fn remove_device(
        &self,
        client: &Client,
        device: OwnedDeviceId,
        password: Option<String>,
    ) -> Result<()> {
        let devices = [device];
        let Err(error) = client.delete_devices(&devices, None).await else {
            return Ok(());
        };
        let Some(info) = error.as_uiaa_response() else {
            return Err(error.into());
        };
        let Some(password) = password else {
            return Err(Error::new(
                "needs_password",
                "Enter your password to remove a device.",
            ));
        };
        let auth: AuthData = account::password_auth(client, &password, info.session.clone());
        client
            .delete_devices(&devices, Some(auth))
            .await
            .map_err(account::wrong_password)?;
        Ok(())
    }

    async fn flow(&self, active: &Active, id: &str) -> Result<Flow> {
        let flows = active.verifications.lock().await;
        flows
            .get(id)
            .cloned()
            .ok_or_else(|| Error::not_found("check"))
    }

    async fn follow_request(&self, active: &Arc<Active>, request: VerificationRequest) -> String {
        // Whoever asks picks the number. With somebody else's in it, a yes to one would go to the other.
        let id = format!("{} {}", request.other_user_id(), request.flow_id());
        let mut flows = active.verifications.lock().await;
        if flows.contains_key(&id) {
            return id;
        }
        flows.insert(id.clone(), Flow::Request(request.clone()));
        drop(flows);

        let engine = self.clone();
        let weak = Arc::downgrade(active);
        let flow = id.clone();
        active.spawn(async move {
            let base = json!({
                "flow": flow,
                "user": request.other_user_id(),
                "own_device": request.is_self_verification(),
                "incoming": !request.we_started(),
            });
            let tell = |step: &str, extra: Value| {
                let mut data = base.clone();
                data["step"] = json!(step);
                if let (Some(data), Value::Object(extra)) = (data.as_object_mut(), extra) {
                    data.extend(extra);
                }
                engine.emit("trust.verification", data);
            };

            let mut states = std::pin::pin!(request.changes());
            let mut state = Some(request.state());
            let mut asking = None;
            // Whether the question still stands there, and nobody here has said yes.
            let mut only_asked = false;
            while let Some(now) = state {
                if !matches!(now, VerificationRequestState::Cancelled(_)) {
                    only_asked = matches!(now, VerificationRequestState::Requested { .. });
                }
                match now {
                    VerificationRequestState::Created { .. } => tell("waiting", json!({})),
                    VerificationRequestState::Requested {
                        other_device_data, ..
                    } => {
                        asking = Some(other_device_data.device_id().to_owned());
                        tell("asked", json!({}));
                    }
                    VerificationRequestState::Ready { .. } => {
                        // Both sides may start. The SDK settles who goes first.
                        if request.we_started() {
                            match request.start_sas().await {
                                Ok(Some(sas)) => {
                                    return engine.follow_sas(weak, flow.clone(), sas, tell).await;
                                }
                                Ok(None) => (),
                                // Nobody waits for pictures that can't come any more.
                                Err(error) => {
                                    tracing::warn!("Couldn't start the check: {error}");
                                    let _ = request.cancel().await;
                                }
                            }
                        }
                        tell("starting", json!({}));
                    }
                    VerificationRequestState::Transitioned { verification, .. } => {
                        if let Verification::SasV1(sas) = verification {
                            return engine.follow_sas(weak, flow.clone(), sas, tell).await;
                        }
                    }
                    // Another device of ours did it.
                    VerificationRequestState::Done => {
                        // Whoever asks can say so themselves. For a device it counts only if it's
                        // approved now, and that takes knowing which one it is.
                        let knows = asking.is_some() || !request.is_self_verification();
                        let user = request.other_user_id();
                        let signed = knows && is_signed(&weak, user, asking.as_deref()).await;
                        return tell(if signed { "done" } else { "unsigned" }, json!({}));
                    }
                    VerificationRequestState::Cancelled(info) => {
                        return tell(
                            "cancelled",
                            cancelled(
                                info.reason(),
                                info.cancel_code(),
                                only_asked,
                                info.cancelled_by_us(),
                            ),
                        );
                    }
                }
                state = states.next().await;
            }
        });
        id
    }

    async fn follow_sas(
        &self,
        active: std::sync::Weak<Active>,
        flow: String,
        sas: SasVerification,
        tell: impl Fn(&str, Value),
    ) {
        if let Some(active) = active.upgrade() {
            active
                .verifications
                .lock()
                .await
                .insert(flow.clone(), Flow::Sas(sas.clone()));
        }
        // Held only while it's needed, so that closing the account ends this.
        let account = active;
        let mut states = std::pin::pin!(sas.changes());
        let mut state = Some(sas.state());
        while let Some(now) = state {
            match now {
                SasState::Started { .. } if !sas.we_started() => {
                    if let Err(error) = sas.accept().await {
                        tracing::warn!("Couldn't accept the check: {error}");
                        let _ = sas.cancel().await;
                    }
                }
                SasState::KeysExchanged { emojis, decimals } => {
                    let emoji: Option<Vec<_>> = emojis.map(|emojis| {
                        let all = emojis.emojis.iter();
                        all.map(|one| json!([one.symbol, one.description]))
                            .collect()
                    });
                    tell("compare", json!({ "emoji": emoji, "numbers": decimals }));
                }
                SasState::Confirmed => tell("confirmed", json!({})),
                SasState::Done { .. } => {
                    // The pictures matched. What counts later is the signature that says so. Waiting for it takes a
                    // while, and another comparison can find a difference meanwhile. That one counts then.
                    let at = crate::clock::heard_at();
                    let device = sas.other_device().device_id();
                    let signed = is_signed(&account, sas.other_user_id(), Some(device)).await;
                    if signed && let Some(active) = account.upgrade() {
                        let user = sas.other_user_id();
                        if let Err(error) = crate::own::note_about(&active.client, user).await {
                            tracing::warn!("The other devices may not hear of this: {error}");
                        }
                        forget_told(&active.client, sas.other_user_id()).await;
                        let noted = note_different(&active.client, sas.other_user_id(), false, at);
                        if let Err(error) = noted.await {
                            tracing::error!("It isn't noted what a comparison said: {error}");
                            keep_writing_different(&active);
                        }
                        let (engine, user) = (self.clone(), sas.other_user_id().to_owned());
                        let account = account.clone();
                        // Asking the server who is in those chats can take a while on a bad line.
                        active.spawn(async move {
                            if let Some(active) = account.upgrade() {
                                engine.send_refused(&active, Some(&user)).await;
                            }
                            tell_own_devices(&account, &user).await;
                        });
                    }
                    tell(if signed { "done" } else { "unsigned" }, json!({}));
                    if let Ok(state) = self.state().await {
                        self.emit("app.state", state);
                    }
                    self.emit(
                        "trust.identities",
                        json!({ "people": [sas.other_user_id()] }),
                    );
                    return;
                }
                SasState::Cancelled(info) => {
                    // The other one said so.
                    if *info.cancel_code() == CancelCode::MismatchedSas
                        && let Some(active) = account.upgrade()
                    {
                        let noted = self.they_differ(&active.client, sas.other_user_id());
                        if let Err(error) = noted.await {
                            tracing::error!("It isn't noted what a comparison said: {error}");
                            keep_writing_different(&active);
                        }
                    }
                    let mut data = cancelled(
                        info.reason(),
                        info.cancel_code(),
                        false,
                        info.cancelled_by_us(),
                    );
                    data["unsent"] = json!(UNSENT.lock().expect("not poisoned").remove(&flow));
                    return tell("cancelled", data);
                }
                _ => (),
            }
            state = states.next().await;
        }
    }

    /// Somebody may be in between. Once the window with the pictures is closed, nothing else would say so.
    async fn they_differ(&self, client: &Client, user: &UserId) -> Result<()> {
        if Some(user) == client.user_id() {
            return Ok(());
        }
        let noted = note_different(client, user, true, crate::clock::heard_at()).await;
        // Also if the disk is full: it counts from now on, as long as the app runs.
        self.emit("trust.identities", json!({ "people": [user] }));
        if !noted? {
            return Ok(());
        }
        if let Err(error) = crate::own::tell_about(client, user).await {
            tracing::info!("The other devices hear later that pictures were different: {error}");
        }
        Ok(())
    }

    pub(crate) fn watch_trust(&self, active: &Arc<Active>) {
        let client = active.client.clone();
        let weak = Arc::downgrade(active);
        // The app was locked before this could be written down.
        let waits = NOT_WRITTEN
            .lock()
            .expect("not poisoned")
            .contains_key(&device_of(&client));
        if waits {
            keep_writing_different(active);
        }

        // Someone asks to compare emoji: another device of ours, or a contact. The app only asks
        // devices directly, so a request in a chat isn't from it.
        let (engine, account) = (self.clone(), weak.clone());
        client.add_event_handler(
            move |event: ToDeviceKeyVerificationRequestEvent, client: Client| {
                let (engine, account) = (engine.clone(), account.clone());
                async move {
                    engine
                        .incoming(
                            &client,
                            account,
                            &event.sender,
                            event.content.transaction_id.as_str(),
                        )
                        .await;
                }
            },
        );
        // Another device of theirs made a recovery key, and here one still waits to be seen.
        let engine = self.clone();
        client.add_event_handler(move |_: SecretStorageDefaultKeyEvent, client: Client| {
            let engine = engine.clone();
            async move {
                let store = client.state_store();
                let waits = store.get_custom_value(NEW_RECOVERY).await;
                // One that waits here keeps the page for itself.
                let waits = matches!(waits, Ok(Some(_)));
                if (!waits || !engine.has_unseen_recovery(&client).await)
                    && let Ok(state) = engine.state().await
                {
                    engine.emit("app.state", state);
                }
            }
        });
        // What people call themselves stands in what they write, and how long it stays.
        let (engine, account) = (self.clone(), weak.clone());
        client.add_event_handler(
            move |event: Raw<AnySyncTimelineEvent>,
                  info: Option<EncryptionInfo>,
                  client: Client,
                  room: Room| {
                let (engine, account) = (engine.clone(), account.clone());
                async move {
                    let name = crate::names::read(&client, &event, info.as_ref()).await;
                    let timer = crate::timer::read(&room, [(&event, info.as_ref())]).await;
                    let mut is_news = false;
                    for one in [name, timer] {
                        match one {
                            Ok(news) => is_news |= news,
                            Err(error) => tracing::warn!("A word couldn't be kept: {error}"),
                        }
                    }
                    if is_news && let Some(active) = account.upgrade() {
                        engine.somebody_has_a_name(&active);
                    }
                }
            },
        );
        self.go_on_starting_over(active, None);
        self.complete_identity(active);
        // New room keys go to the backup, a little later so that they go together.
        let (engine, encryption) = (self.clone(), client.encryption());
        let account = weak.clone();
        active.spawn(async move {
            encryption.wait_for_e2ee_initialization_tasks().await;
            let backup = encryption.symmetric_backup();
            let Some(keys) = encryption.room_keys_received_stream().await else {
                return;
            };
            let mut keys = std::pin::pin!(keys);
            let Some(behind) = account.upgrade().map(|active| active.backup_behind.clone()) else {
                return;
            };
            // Since when the server has had no backup of this account's key, and when it got one again last.
            let (mut lost, mut made) = (None::<Instant>, None::<Instant>);
            let mut looked = None::<Instant>;
            let is_time =
                |at: Instant, minutes: u64| at.elapsed() >= Duration::from_secs(60 * minutes);
            loop {
                let mut wait = Duration::from_secs(2);
                if looked.is_none_or(|looked| is_time(looked, LOOK_FOR_BACKUP)) {
                    let Some(active) = account.upgrade() else {
                        return;
                    };
                    let _turn = active.backup.lock().await;
                    if backup.is_enabled().await.unwrap_or(false) {
                        match backup.is_still_there().await {
                            Ok(true) => looked = Some(Instant::now()),
                            Ok(false) => engine.tell_state().await,
                            Err(error) => tracing::info!("Couldn't look for the backup: {error}"),
                        }
                    }
                }
                // Whoever has only the password can delete it. Another device of the user can have made a new key as
                // well, and says so soon.
                if matches!(backup.is_enabled().await, Ok(false))
                    && matches!(backup.key().await, Ok(Some(_)))
                {
                    wait = Duration::from_secs(60);
                    let since = lost.get_or_insert_with(Instant::now);
                    if is_time(*since, 10) && made.is_none_or(|made| is_time(made, 60)) {
                        let Some(active) = account.upgrade() else {
                            return;
                        };
                        // The user can make a new key at any moment, or start over.
                        let _turn = active.backup.lock().await;
                        if can_come_back(&active.client).await {
                            match backup.make_again().await {
                                Ok(true) => {
                                    made = Some(Instant::now());
                                    tracing::warn!("The backup was gone, and is made once more");
                                    engine.tell_state().await;
                                    continue;
                                }
                                Ok(false) => (),
                                Err(error) => {
                                    tracing::warn!("The backup can't be made again: {error}");
                                }
                            }
                        }
                    }
                } else {
                    lost = None;
                }
                if backup.is_enabled().await.unwrap_or(false) {
                    let Some(active) = account.upgrade() else {
                        return;
                    };
                    let _turn = active.backup.lock().await;
                    match backup.upload().await {
                        Ok(count) => {
                            if count > 0 {
                                engine.emit("trust.backed_up", json!({ "count": count }));
                            }
                            if engine.0.backup_failed.swap(0, Ordering::Relaxed) >= LATE {
                                engine.tell_state().await;
                            }
                        }
                        Err(error) => {
                            tracing::warn!("The backup is behind: {error}");
                            if engine.0.backup_failed.fetch_add(1, Ordering::Relaxed) + 1 == LATE {
                                engine.tell_state().await;
                            }
                            wait = Duration::from_secs(60);
                        }
                    }
                }
                // A new key, or another try.
                if wait.as_secs() > 2 {
                    tokio::time::sleep(wait).await;
                    continue;
                }
                tokio::select! {
                    key = keys.next() => {
                        if key.is_none() {
                            return;
                        }
                    }
                    () = behind.notified() => (),
                    () = tokio::time::sleep(Duration::from_secs(60 * LOOK_FOR_BACKUP)) => (),
                }
                tokio::time::sleep(wait).await;
            }
        });

        let (engine, account) = (self.clone(), weak.clone());
        let kinds = vec![BACKUP_KEY_EVENT.into()];
        let mut messages = Box::pin(client.subscribe_to_custom_to_device_messages(kinds));
        active.spawn(async move {
            // One that came before the app ended is tried once more, and then as long as the server
            // doesn't answer.
            let mut wait = Duration::from_secs(5);
            loop {
                let next = tokio::time::timeout(wait, messages.next()).await;
                let Some(active) = account.upgrade() else {
                    return;
                };
                let used = match next {
                    Ok(Some(message)) => engine.receive_backup_key(&active, message).await,
                    Ok(None) => return,
                    Err(_) => engine.use_new_backup_key(&active).await,
                };
                if let Err(error) = used {
                    tracing::warn!("Didn't use a key for the backup: {error}");
                }
                let waits = active
                    .client
                    .state_store()
                    .get_custom_value(NEW_BACKUP_KEY)
                    .await;
                wait = match waits {
                    Ok(None) => Duration::MAX,
                    _ => Duration::from_secs(60),
                };
            }
        });

        // What someone deleted with an identity that wasn't known here.
        let (encryption, account) = (client.encryption(), weak.clone());
        active.spawn(async move {
            let Ok(changes) = encryption.user_identities_stream().await else {
                return;
            };
            let mut changes = std::pin::pin!(changes);
            loop {
                // At the start too: the app can have ended before it looked, or its disk was full.
                let Some(active) = account.upgrade() else {
                    return;
                };
                let Some(cache) = active.client.event_cache().cloned() else {
                    return;
                };
                cache.look_at_waiting_redactions(&active.client).await;
                drop(active);
                tokio::select! {
                    change = changes.next() => if change.is_none() {
                        return;
                    },
                    () = cache.redaction_waits() => {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                }
            }
        });

        // Tell the interface when someone's identity or our own approval changes.
        let (engine, encryption) = (self.clone(), client.encryption());
        let account = weak.clone();
        let own = client.user_id().expect("signed in").to_owned();
        active.spawn(async move {
            let Ok(changes) = encryption.user_identities_stream().await else {
                return;
            };
            let mut changes = std::pin::pin!(changes);
            // The app can have ended right after this device was approved.
            if let Some(active) = account.upgrade() {
                engine.go_on_if_approved(&active).await;
            }
            while let Some(change) = changes.next().await {
                let people: Vec<_> = change.new.keys().chain(change.changed.keys()).collect();
                if let Some(active) = account.upgrade() {
                    let people: Vec<_> = people.iter().map(|user| (*user).clone()).collect();
                    if let Err(error) = crate::own::compare(&active.client, &people).await {
                        tracing::warn!("Who somebody is wasn't compared: {error}");
                    }
                }
                engine.emit("trust.identities", json!({ "people": people }));
                // Only whoever knows their keys can say to others in a group who they are.
                if let Some(active) = account.upgrade()
                    && let Some(changed) = active.people_changed.get()
                {
                    for room in active.client.joined_rooms() {
                        for user in people.iter().filter(|user| ***user != own) {
                            if matches!(room.get_member_no_sync(user).await, Ok(Some(_))) {
                                let _ = changed.send(room.room_id().to_owned());
                                break;
                            }
                        }
                    }
                }
                // Compared on another device. What waited here for that goes now.
                let changed: Vec<_> = change.changed.keys().cloned().collect();
                let (sending, weak) = (engine.clone(), account.clone());
                let Some(active) = account.upgrade() else {
                    return;
                };
                active.spawn(async move {
                    for user in changed {
                        let Some(active) = weak.upgrade() else {
                            return;
                        };
                        if active.client.user_id() == Some(&*user) {
                            continue;
                        }
                        let encryption = active.client.encryption();
                        let identity = encryption.get_user_identity(&user).await;
                        let Ok(Some(identity)) = identity else {
                            continue;
                        };
                        // What they wrote before anybody said that it's them.
                        if !identity.needs_approval()
                            && let Some(cache) = active.client.event_cache()
                        {
                            cache.open_what_waited_for(&user).await;
                        }
                        // Accepted on another device counts here as well.
                        if !identity.needs_approval() {
                            sending.send_refused(&active, Some(&user)).await;
                        }
                    }
                });
                drop(active);
                if people.contains(&&own) {
                    if let Some(active) = account.upgrade() {
                        engine.go_on_if_approved(&active).await;
                    }
                    if let Ok(state) = engine.state().await {
                        engine.emit("app.state", state);
                    }
                }
            }
        });
        // A device can get its certificate, or lose what made it count, without a new identity.
        let (engine, encryption) = (self.clone(), client.encryption());
        let account = weak.clone();
        active.spawn(async move {
            let Ok(changes) = encryption.devices_stream().await else {
                return;
            };
            let mut changes = std::pin::pin!(changes);
            while let Some(change) = changes.next().await {
                let people: Vec<_> = change.new.keys().chain(change.changed.keys()).collect();
                if !people.is_empty() {
                    if let Some(active) = account.upgrade()
                        && people
                            .iter()
                            .any(|user| active.client.user_id() == Some(&***user))
                    {
                        engine.go_on_if_approved(&active).await;
                    }
                    engine.emit("trust.identities", json!({ "people": people }));
                    if let Some(active) = account.upgrade() {
                        crate::rooms::look_at_calls(&active.client);
                    }
                    // What was written to someone between two phones goes now, or to someone who
                    // has just updated the app.
                    if let Some(active) = account.upgrade() {
                        let reasons = [
                            matrix_sdk::send_queue::NO_KEYS,
                            "keys_incomplete",
                            "needs_update",
                        ];
                        active.client.send_queue().try_again(&reasons).await;
                    }
                }
            }
        });
        let (engine, encryption) = (self.clone(), client.encryption());
        active.spawn(async move {
            let Some(mut refused) = encryption.own_certificate_refused().await else {
                return;
            };
            // It starts with what `app.state` says anyway.
            let _ = refused.next_now();
            while refused.next().await.is_some() {
                if let Ok(state) = engine.state().await {
                    engine.emit("app.state", state);
                }
            }
        });
        let (engine, encryption) = (self.clone(), client.encryption());
        active.spawn(async move {
            let mut state = encryption.verification_state();
            while let Some(now) = state.next().await {
                if now != VerificationState::Unknown
                    && let Ok(state) = engine.state().await
                {
                    engine.emit("app.state", state);
                }
            }
        });
    }

    async fn incoming(
        &self,
        client: &Client,
        active: std::sync::Weak<Active>,
        sender: &UserId,
        flow: &str,
    ) {
        let encryption = client.encryption();
        let request = encryption.get_verification_request(sender, flow).await;
        let Some(active) = active.upgrade() else {
            return;
        };
        // The question covers the whole app.
        if client.user_id() != Some(sender) {
            let (now, most) = (Instant::now(), COMPARISONS_AN_HOUR);
            // Whoever has an account here could put the question on the screen of anybody whose address they
            // know, and see from the answer that they're there.
            if client.is_user_ignored(sender).await
                || !crate::rooms::shares_a_chat(client, sender).await
                || !active.comparisons.may(sender, now, most, HOUR)
            {
                tracing::info!("Ignored a request to compare pictures");
                return;
            }
        }
        if let Some(request) = request {
            self.follow_request(&active, request).await;
            return;
        }
        // Whoever has just signed in here doesn't know the devices of others yet, and theirs can be
        // a new one. The keys of messages wait for this handler, so it doesn't ask the server.
        let (engine, account) = (self.clone(), Arc::downgrade(&active));
        let (sender, flow) = (sender.to_owned(), flow.to_owned());
        active.spawn(async move {
            for pause in STRANGER_AGAIN {
                tokio::time::sleep(pause).await;
                let Some(active) = account.upgrade() else {
                    return;
                };
                let _turn = active.strangers.lock().await;
                let taken = encryption.take_up_verification_request(&sender, &flow);
                match crate::error::soon(taken).await {
                    Ok(Some(request)) => {
                        return drop(engine.follow_request(&active, request).await);
                    }
                    Ok(None) => (),
                    Err(error) => {
                        tracing::warn!("A request to compare pictures from a new device: {error}");
                    }
                }
                if !encryption.verification_request_waits(&sender, &flow).await {
                    return;
                }
            }
        });
    }
}

async fn told(client: &Client, user: &UserId) -> Result<Option<String>> {
    let key = format!("{TOLD}{user}");
    let saved = client
        .state_store()
        .get_custom_value(key.as_bytes())
        .await?;
    Ok(saved.and_then(|saved| String::from_utf8(saved).ok()))
}

async fn remember_told(client: &Client, user: &UserId, identity: &str) -> Result<()> {
    let key = format!("{TOLD}{user}");
    let store = client.state_store();
    store
        .set_custom_value(key.as_bytes(), identity.into())
        .await?;
    Ok(())
}

/// Whether the pictures were different the last time that the user compared them with somebody, and when that was. Only
/// of those with whom they ever were.
pub(crate) type Different = BTreeMap<OwnedUserId, (bool, u64)>;

/// More than anybody compares.
const MOST: usize = 1000;

/// What couldn't be written down yet, on a full disk for example, and of which device.
static NOT_WRITTEN: std::sync::Mutex<BTreeMap<String, Different>> =
    std::sync::Mutex::new(BTreeMap::new());

fn device_of(client: &Client) -> String {
    let (user, device) = (client.user_id(), client.device_id());
    format!("{user:?} {device:?}")
}

/// An error if it can't be read right now: whoever took that for nobody would show somebody as verified again.
pub(crate) async fn all_different(client: &Client) -> Result<Different> {
    let saved = client.state_store().get_custom_value(DIFFERENT).await?;
    let saved = saved.and_then(|saved| {
        let read = serde_json::from_slice::<Different>(&saved);
        read.inspect_err(|error| {
            tracing::error!("It's damaged with whom pictures were different: {error}")
        })
        .ok()
    });
    let mut all = saved.unwrap_or_default();
    let waiting = NOT_WRITTEN.lock().expect("not poisoned");
    for (user, word) in waiting.get(&device_of(client)).into_iter().flatten() {
        let word_here = all.entry(user.clone()).or_insert(*word);
        if (word.1, word.0) > (word_here.1, word_here.0) {
            *word_here = *word;
        }
    }
    Ok(all)
}

/// Whether somebody may be in between, until a comparison says otherwise. An older one doesn't count any more.
pub(crate) async fn differs(client: &Client, user: &UserId) -> Result<bool> {
    let all = all_different(client).await?;
    Ok(all.get(user).is_some_and(|(different, _)| *different))
}

/// Until it's written down.
fn keep_writing_different(active: &Arc<Active>) {
    let account = Arc::downgrade(active);
    active.spawn(async move {
        for wait in [5, 60].into_iter().chain([600; 100]) {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let Some(active) = account.upgrade() else {
                return;
            };
            let client = &active.client;
            let waiting = NOT_WRITTEN
                .lock()
                .expect("not poisoned")
                .get(&device_of(client))
                .cloned();
            let Some(waiting) = waiting else { return };
            if take_in_different(client, waiting.clone()).await.is_err() {
                continue;
            }
            for user in waiting.keys() {
                if let Err(error) = crate::own::tell_about(client, user).await {
                    tracing::warn!("The other devices hear of this later: {error}");
                }
            }
            return;
        }
    });
}

async fn note_different(client: &Client, user: &UserId, different: bool, at: u64) -> Result<bool> {
    // That it's different is said again with its new time: a word from before can still be on its way that it was the
    // same once more.
    if !different && differs(client, user).await.is_ok_and(|before| !before) {
        return Ok(false);
    }
    let word = (different, at);
    let changed = take_in_different(client, [(user.to_owned(), word)].into()).await?;
    if (different || !changed.is_empty())
        && let Err(error) = crate::own::note_about(client, user).await
    {
        tracing::warn!("The other devices may not hear of this: {error}");
    }
    Ok(!changed.is_empty())
}

/// Another device of this user says so. Its clock can have been ahead, and then nothing later would count.
pub(crate) async fn hear_who_is_different(
    client: &Client,
    mut all: Different,
) -> Result<Vec<OwnedUserId>> {
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let now = crate::clock::heard_at();
    // As if it had been said now, it would be newer each time that it's said, and than a warning from in between. So
    // that they were the same again counts only once its time has come.
    all.retain(|_, (different, at)| *different || !crate::clock::is_to_come(*at));
    all.values_mut().for_each(|(_, at)| *at = (*at).min(now));
    // One that was stolen can name as many as it likes.
    let known = all_different(client).await.unwrap_or_default();
    if known.len() + all.len() > MOST {
        // Whoever somebody compares pictures with is in a chat with them.
        let there = people_in_chats(client).await;
        all.retain(|user, _| known.contains_key(user) || there.contains(user));
    }
    take_in_different(client, all).await
}

async fn people_in_chats(client: &Client) -> BTreeSet<OwnedUserId> {
    let mut all = BTreeSet::new();
    for room in client.joined_rooms() {
        let there = room.members_no_sync(RoomMemberships::ACTIVE).await;
        let there = there.unwrap_or_default();
        all.extend(there.iter().map(|one| one.user_id().to_owned()));
    }
    all
}

/// The later word counts. Returns with whom that changes something.
async fn take_in_different(client: &Client, more: Different) -> Result<Vec<OwnedUserId>> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if more.is_empty() {
        return Ok(Vec::new());
    }
    let _turn = TURN.lock().await;
    // It counts at once, and until it's written down.
    let mut waits = {
        let mut waiting = NOT_WRITTEN.lock().expect("not poisoned");
        let waiting = waiting.entry(device_of(client)).or_default();
        waiting.clone()
    };
    let before = all_different(client).await;
    let known = before.as_ref().ok().cloned().unwrap_or_default();
    let mut changed = Vec::new();
    let mut news = BTreeSet::new();
    for (user, (different, at)) in more {
        let word = known.get(&user).copied();
        // This device's own clock was ahead when the user said so here.
        let word = word.filter(|(before, at)| *before || !crate::clock::is_to_come(*at));
        // Of two from the same moment the warning counts, whichever comes first. The same once more, for what isn't
        // written down yet.
        let now = (at, different);
        let is_known = |before| now < before || now == before && !waits.contains_key(&user);
        if word.is_some_and(|(before, at)| is_known((at, before))) {
            continue;
        }
        if word.is_some_and(|(before, _)| before) != different {
            changed.push(user.clone());
        }
        news.insert(user.clone());
        waits.insert(user, (different, at));
    }
    let device = device_of(client);
    NOT_WRITTEN
        .lock()
        .expect("not poisoned")
        .insert(device.clone(), waits.clone());
    before?;
    let mut all = known;
    for (user, word) in waits {
        let is_news = news.contains(&user);
        let here = all.entry(user).or_insert(word);
        if is_news || (word.1, word.0) >= (here.1, here.0) {
            *here = word;
        }
    }
    while all.len() > MOST {
        // With whom they were the same again says nothing that isn't so without it. A warning never goes for another.
        let same = all.iter().filter(|(_, (different, _))| !different);
        let oldest = same
            .min_by_key(|(_, (_, at))| *at)
            .map(|(user, _)| user.clone());
        let Some(oldest) = oldest else { break };
        all.remove(&oldest);
    }
    let store = client.state_store();
    store
        .set_custom_value(DIFFERENT, serde_json::to_vec(&all)?)
        .await?;
    NOT_WRITTEN.lock().expect("not poisoned").remove(&device);
    Ok(changed)
}

async fn forget_told(client: &Client, user: &UserId) {
    let key = format!("{TOLD}{user}");
    let _ = client
        .state_store()
        .remove_custom_value(key.as_bytes())
        .await;
}

/// Did comparing pictures leave a signature? It takes a key that this device may
/// not have, and a server that passes it on.
async fn is_signed(active: &Weak<Active>, user: &UserId, device: Option<&DeviceId>) -> bool {
    for _ in 0..30 {
        let Some(active) = active.upgrade() else {
            return false;
        };
        let encryption = active.client.encryption();
        let identity = encryption.request_user_identity(user).await.ok().flatten();
        let signed = if active.client.user_id() == Some(user) {
            let mut signed = true;
            for device in active.client.device_id().into_iter().chain(device) {
                let device = encryption.get_device(user, device).await.ok().flatten();
                signed &= device.is_some_and(|device| device.is_cross_signed_by_owner());
            }
            signed
        } else {
            identity.is_some_and(|identity| identity.is_verified())
        };
        if signed {
            return true;
        }
        drop(active);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// What is known here is nearly always the newest, so nobody waits long for the server, and it can't
/// keep back what this device knows by refusing.
async fn newest_identity(
    client: &Client,
    user: &matrix_sdk::ruma::UserId,
) -> Result<Option<UserIdentity>> {
    let encryption = client.encryption();
    let newest = encryption.request_user_identity(user);
    Ok(match timeout(Duration::from_secs(4), newest).await {
        Ok(Ok(identity)) => identity,
        _ => encryption.get_user_identity(user).await?,
    })
}

/// The checks where “They match” didn't get out. Nobody has to fear that somebody is in between.
static UNSENT: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());

/// If the yes doesn't get out, it counts as said here all the same, and both would wait for ten minutes.
async fn accept(request: &VerificationRequest) -> Result<()> {
    let said = request.accept_with_methods(vec![VerificationMethod::SasV1]);
    if let Err(error) = said.await {
        let _ = request.cancel().await;
        return Err(error.into());
    }
    Ok(())
}

/// A comparison ended early. An app that doesn't know our way to compare says so with this code.
fn cancelled(reason: &str, code: &CancelCode, only_asked: bool, by_us: bool) -> Value {
    json!({
        "reason": reason,
        "update": *code == CancelCode::UnknownMethod,
        // Another device of the same person took it, and goes on with it. Later on this could
        // only be somebody who wants a warning to go away.
        "elsewhere": only_asked && *code == CancelCode::Accepted,
        // This device didn't wait any longer. Of somebody else that could be an excuse.
        "late": by_us && *code == CancelCode::Timeout,
    })
}

/// The name of a device as whoever signed in wrote it, without what could turn the text around
/// or hide in it, and not longer than a line.
pub(crate) fn tidy(name: &str) -> String {
    let hidden = |sign: &char| {
        sign.is_control()
            || matches!(sign, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let mut name: Vec<char> = name.chars().filter(|sign| !hidden(sign)).collect();
    if name.len() > 60 {
        name.truncate(59);
        name.push('…');
    }
    name.iter().collect::<String>().trim().to_owned()
}

/// The library asks a failing server again and again for a quarter of an hour.
/// Nobody waits that long in front of a button.
async fn in_time<T>(work: impl Future<Output = T>) -> Result<T> {
    let answer = timeout(Duration::from_secs(20), work).await;
    answer.map_err(|_| Error::new("offline", "The server doesn’t answer. Try again later."))
}

/// The same for a row of requests. On a slow server each of them takes seconds, and cut off in the middle
/// all begin anew with the next try.
async fn in_long_time<T>(work: impl Future<Output = T>) -> Result<T> {
    let answer = timeout(Duration::from_secs(120), work).await;
    answer.map_err(|_| Error::new("offline", "The server doesn’t answer. Try again later."))
}

/// Why a recovery key opens nothing.
///
/// Whoever hears that a right one is wrong starts over, and loses the messages from before and everybody's
/// trust. That's what a dishonest server would want, and it can bring it about by showing another account's
/// things. So what the key says about itself is one thing, and what the server shows another.
fn not_unlocked(error: SecretStorageError, typed: &str) -> Error {
    use matrix_sdk::encryption::{identities::ManualVerifyError, secret_storage::ImportError};
    let said = |code, message| Error::new(code, message);
    let is_whole = SecretStorageKey::is_whole(&only_the_key(typed));
    match error {
        SecretStorageError::Sdk(error)
        | SecretStorageError::ImportError {
            error: ImportError::Sdk(error),
            ..
        } => error.into(),
        SecretStorageError::Verification(ManualVerifyError::Http(error)) => {
            matrix_sdk::Error::from(error).into()
        }
        _ if !is_whole => said(
            "wrong_recovery_key",
            "That isn’t a whole recovery key. Look for a letter that’s missing or wrong. Capital and small letters count, and there’s no 0, no capital O or I and no small l in it.",
        ),
        // This device is full, or its files are damaged.
        SecretStorageError::Storage(error) => matrix_sdk::Error::from(error).into(),
        // Whoever switches it off leaves something empty there.
        SecretStorageError::MissingKeyInfo { .. } | SecretStorageError::Json(_) => said(
            "no_recovery_key",
            "Your key is whole, but the server shows none for this account. Don’t start over yet: ask whoever runs the server.",
        ),
        SecretStorageError::SecretStorageKey(_) => said(
            "other_recovery_key",
            "Your key is whole, but it isn’t the one that the server shows for this account. If you made a newer one, use that. If this is the newest, don’t start over yet: ask whoever runs the server.",
        ),
        error => {
            tracing::warn!("The recovery key fits, but not what it opens: {error}");
            kept_back()
        }
    }
}

fn kept_back() -> Error {
    Error::new(
        "keys_kept_back",
        "Your key is whole, but the server doesn’t show what belongs to it. Don’t start over yet: try again, or ask whoever runs the server.",
    )
}

fn secret_storage(error: impl std::fmt::Display) -> Error {
    tracing::warn!("Secret storage: {error}");
    Error::new(
        "recovery",
        "The recovery key couldn’t be set up. Try again. Until that works, the one from before may open nothing.",
    )
}

/// The recovery key without the title of the file that the app saves it in, for whoever pastes all of it.
fn only_the_key(typed: &str) -> String {
    let words: Vec<_> = typed.split_whitespace().collect();
    let titles: [&[&str]; 2] = [&["nacre", "recovery", "key"], &["recovery", "key"]];
    let is_title = |title: &&[&str]| {
        words.len() > title.len()
            && words
                .iter()
                .zip(*title)
                .all(|(word, part)| word.trim_end_matches(':').eq_ignore_ascii_case(part))
    };
    let title = titles.iter().find(|title| is_title(title));
    let key = words[title.map_or(0, |title| title.len())..].join(" ");
    // Some write the groups down with something between them. Other apps allow words of one's own, so only if it's
    // a whole key without that.
    let signs: String = key
        .chars()
        .filter(|sign| sign.is_ascii_alphanumeric())
        .collect();
    if SecretStorageKey::is_whole(&signs) {
        return signs;
    }
    key
}

#[cfg(test)]
mod tests {
    use matrix_sdk::encryption::secret_storage::{
        DecodeError, SecretStorageError, SecretStorageKey,
    };

    use super::{not_unlocked, only_the_key, tidy};

    #[test]
    fn a_recovery_key_that_was_made_meanwhile_isnt_lost() {
        let names = |all: &[&str]| all.iter().map(ToString::to_string).collect::<Vec<_>>();
        let known = names(&["first", "second"]);
        let lost = |there: Option<&str>| {
            super::lost_recoveries("second".into(), there.map(Into::into), &known)
        };
        assert_eq!(lost(Some("second")), names(&[]));
        assert_eq!(lost(Some("third")), names(&[]));
        assert_eq!(lost(Some("first")), names(&["second", "first"]));
        assert_eq!(lost(None), names(&["second"]));
    }

    #[test]
    fn a_key_can_be_typed_with_something_between_its_groups() {
        let key = SecretStorageKey::new().to_base58();
        let plain = key.replace(' ', "");
        for between in ["-", " - ", ".", ", ", "–"] {
            assert_eq!(only_the_key(&key.replace(' ', between)), plain);
        }
        assert_eq!(only_the_key("four words-of my own"), "four words-of my own");
    }

    #[test]
    fn a_whole_key_is_never_called_wrong() {
        let key = SecretStorageKey::new().to_base58();
        let code = |error: SecretStorageError| not_unlocked(error, &key).code;
        // One letter is missing, whatever the server says.
        for error in [
            DecodeError::Parity(1, 2).into(),
            SecretStorageError::MissingKeyInfo { key_id: None },
            DecodeError::MacLength(32, 1).into(),
        ] {
            assert_eq!(not_unlocked(error, &key[1..]).code, "wrong_recovery_key");
        }
        // The server says these.
        assert_eq!(
            code(SecretStorageError::MissingKeyInfo { key_id: None }),
            "no_recovery_key"
        );
        assert_eq!(
            code(DecodeError::MacLength(32, 1).into()),
            "other_recovery_key"
        );
        assert_eq!(
            code(SecretStorageError::InconsistentBackupDecryptionKey),
            "keys_kept_back"
        );
    }

    #[test]
    fn the_whole_file_with_the_recovery_key_is_a_recovery_key() {
        for typed in [
            "EsTc 7hKq",
            " EsTc 7hKq\n",
            "Nacre recovery key\n\nEsTc 7hKq\n",
            "Nacre recovery key\r\n\r\nEsTc 7hKq\r\n",
            "Nacre recovery key  EsTc 7hKq ",
            "Recovery key: EsTc 7hKq",
        ] {
            assert_eq!(only_the_key(typed), "EsTc 7hKq");
        }
    }

    #[test]
    fn names_of_devices_stay_on_one_line() {
        assert_eq!(tidy("Nacre on Mira’s phone 📱"), "Nacre on Mira’s phone 📱");
        assert_eq!(tidy("\u{202e}enohp\u{202c}\nApproved"), "enohpApproved");
        assert_eq!(tidy(&"x".repeat(5000)).chars().count(), 60);
        assert_eq!(tidy("\u{200b} \u{2066}"), "");
    }
}
