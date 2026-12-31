//! What a device tells a new one of the same user, and all of them when one is removed.
//!
//! Whoever signs in on another device has only the server there to ask who their contacts are, and who
//! is out of a group. It could show the new device somebody else, or an older state that this user signed
//! once, though the device that they had until then knows better. So that one tells the new one what it
//! knows, encrypted, as soon as the new one is approved.
//!
//! And one that was away for longer than the server keeps messages asks the others. What was said to it
//! meanwhile is gone from the server, also that a chat or a message was deleted.

use std::{
    collections::{BTreeMap, BTreeSet},
    pin::pin,
    sync::Arc,
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, RoomMemberships, ToDeviceMessage,
    encryption::identities::Device,
    event_cache::Deletion,
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedRoomId, OwnedUserId, UserId,
        events::AnyToDeviceEventContent, serde::Raw,
    },
};
use matrix_sdk_base::crypto::CollectStrategy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use crate::{
    Active, Engine, Result, blocked,
    clock::there,
    devices,
    disappearing::{internal, now},
    let_in, rooms, timer, trust,
};

const KIND: &str = "io.github.orion2809.known";
/// `{ "since": … }`, in milliseconds since 1970.
const ASK: &str = "io.github.orion2809.known_ask";
/// Since when the others are to be asked, until they were.
const ASK_SINCE: &[u8] = b"nacre.own.ask_since";
/// This device has just come, and the others may not have told it everything yet.
const NEW: &[u8] = b"nacre.own.new";
/// The choice about receipts, while there's a device that hasn't heard it.
const RECEIPTS_UNHEARD: &[u8] = b"nacre.own.receipts_unheard";
const RECEIPTS: &[u8] = b"nacre.own.receipts";
const DAY: u64 = 24 * 60 * 60 * 1000;
/// A new device hears what was deleted since then.
const LONG_AGO: u64 = 400 * DAY;
const KEY: &[u8] = b"nacre.own.known";
/// The devices that were told.
const TOLD: &[u8] = b"nacre.own.told";
/// The server takes 64 KB for one message, and encrypted it's a third longer.
const AT_ONCE: usize = 200;
/// Each has a signature with it.
const DELETIONS_AT_ONCE: usize = 80;

/// As whom somebody is known: the fingerprint of their identity.
type Who = BTreeMap<OwnedUserId, String>;

/// Whether others see what this user has read. The last word counts, on whatever device it was said.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Receipts {
    on: bool,
    /// In milliseconds since 1970.
    at: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    people: Who,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    blocked: blocked::People,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<OwnedRoomId, let_in::Known>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    timers: BTreeMap<OwnedRoomId, timer::Said>,
    /// The devices of this user that were removed, and when.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    out: BTreeMap<OwnedDeviceId, u64>,
    /// The name of the key of the backup, if one of these knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    distrusted: Option<String>,
    /// The devices that this user has. The server may have shown a new one somebody else's.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    devices: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipts: Option<Receipts>,
    /// Whom the chats for two are with, and nobody for the groups.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    with: BTreeMap<OwnedRoomId, String>,
    /// The chats that this user deleted, and when.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    gone: BTreeMap<OwnedRoomId, u64>,
    /// The messages that whoever wrote them deleted, with their signatures.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    deletions: BTreeMap<OwnedRoomId, Vec<Deletion>>,
    /// That was everything. The app there can be closed while it still reads the rest.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    last: bool,
}

impl Known {
    fn last() -> Self {
        Self {
            last: true,
            ..Self::default()
        }
    }
}

fn in_parts<K: Ord, V>(all: BTreeMap<K, V>) -> Vec<BTreeMap<K, V>> {
    let mut parts = Vec::new();
    let mut all = all.into_iter().peekable();
    while all.peek().is_some() {
        parts.push(all.by_ref().take(AT_ONCE).collect());
    }
    parts
}

/// The people in this user's chats whose identity they went on with. Not those whom the others in a group
/// know as somebody else.
async fn contacts(client: &Client) -> Result<Who> {
    let (mut all, mut unclear) = (BTreeSet::new(), BTreeSet::new());
    for room in client.joined_rooms() {
        let there = room.members_no_sync(RoomMemberships::ACTIVE).await?;
        let there = there.iter().map(|member| member.user_id().to_owned());
        let there: Vec<_> = there.filter(|user| user != room.own_user_id()).collect();
        unclear.extend(let_in::known_otherwise(&room, there.clone()).await?);
        all.extend(there);
    }
    let mut who = Who::new();
    for user in all.difference(&unclear) {
        let identity = client.encryption().get_user_identity(user).await?;
        let identity = identity.filter(|identity| !identity.needs_approval());
        if let Some(name) = identity.and_then(|identity| identity.fingerprint()) {
            who.insert(user.clone(), name);
        }
    }
    Ok(who)
}

/// Tell the user's other devices which ones were removed. The server could keep that to itself, and
/// then they would go on giving them everything.
pub(crate) async fn tell_who_is_out(client: &Client) -> Result<()> {
    let out = devices::who_is_out(client).await?;
    let devices = trust::devices_to_tell(client).await?;
    if out.is_empty() || devices.is_empty() {
        return Ok(());
    }
    let backup = client.encryption().symmetric_backup();
    let distrusted = backup.distrusted_key().await?;
    for out in in_parts(out) {
        let known = Known {
            out,
            distrusted: distrusted.clone(),
            ..Known::default()
        };
        send(client, devices.iter().collect(), &known).await?;
    }
    Ok(())
}

/// Everything that a new device should know, in parts that fit into a message.
async fn all(client: &Client) -> Result<Vec<Known>> {
    let mut parts = Vec::new();
    for out in in_parts(devices::who_is_out(client).await?) {
        parts.push(Known {
            out,
            ..Known::default()
        });
    }
    parts.push(Known {
        devices: devices::seen_here(client).await?,
        distrusted: client
            .encryption()
            .symmetric_backup()
            .distrusted_key()
            .await?,
        receipts: said_about_receipts(client).await?,
        ..Known::default()
    });
    for people in in_parts(contacts(client).await?) {
        parts.push(Known {
            people,
            ..Known::default()
        });
    }
    for blocked in in_parts(blocked::all(client).await?) {
        parts.push(Known {
            blocked,
            ..Known::default()
        });
    }
    let (mut timers, mut with) = (BTreeMap::new(), BTreeMap::new());
    for room in client.joined_rooms() {
        let id = room.room_id().to_owned();
        if let Some(known) = rooms::known_with(&room).await? {
            with.insert(id.clone(), known);
        }
        if let Some(said) = timer::said(&room).await? {
            timers.insert(id.clone(), said);
        }
        if let Some(group) = let_in::known(&room).await? {
            parts.push(Known {
                groups: BTreeMap::from([(id, group)]),
                ..Known::default()
            });
        }
    }
    for with in in_parts(with) {
        parts.push(Known {
            with,
            ..Known::default()
        });
    }
    for timers in in_parts(timers) {
        parts.push(Known {
            timers,
            ..Known::default()
        });
    }
    Ok(parts)
}

/// Tell those of the user's approved devices that this one hasn't told yet. To be called whenever they
/// change, and now and then, because the server may not have taken it. Returns whether all were reached.
/// The user still has to say whether the `unclear` ones are theirs.
pub(crate) async fn tell_new_ones(
    client: &Client,
    devices: &[&Device],
    unclear: &[&Device],
) -> Result<bool> {
    let store = client.state_store();
    let mut names: BTreeSet<_> = devices.iter().map(|device| devices::mark(device)).collect();
    let told: Option<BTreeSet<String>> = match store.get_custom_value(TOLD).await? {
        Some(told) => Some(serde_json::from_slice(&told)?),
        None => None,
    };
    if told.is_none() {
        names.extend(unclear.iter().map(|device| devices::mark(device)));
    }
    let mut all_know = true;
    // Those that were there before this one know at least as much.
    if let Some(told) = &told {
        let new = devices
            .iter()
            .copied()
            .filter(|device| !told.contains(&devices::mark(device)));
        let (out, new): (Vec<_>, Vec<_>) = new.partition(|device| device.is_blacklisted());
        // One that wasn't reached isn't told yet, and neither is one that may come back.
        for device in out {
            names.remove(&devices::mark(device));
        }
        if !new.is_empty() {
            for missed in tell(client, &new).await? {
                all_know = false;
                let missed = new.iter().find(|device| *device.device_id() == missed);
                if let Some(device) = missed {
                    names.remove(&devices::mark(device));
                }
            }
        }
    }
    if told.as_ref() != Some(&names) {
        store
            .set_custom_value(TOLD, serde_json::to_vec(&names)?)
            .await?;
    }
    Ok(all_know)
}

/// This device was away since then, and the server hasn't kept all that was said meanwhile.
pub(crate) async fn note_absence(client: &Client, since: u64) -> Result<()> {
    let store = client.state_store();
    let before = store.get_custom_value(ASK_SINCE).await?;
    let before = before.and_then(|before| serde_json::from_slice::<ToAsk>(&before).ok());
    // If it isn't through with an earlier one yet, that is asked with this. Those that it asked already
    // are asked again: their answers may be among what is gone from the server by now.
    let to_ask = ToAsk::anew(before, since, now());
    store
        .set_custom_value(ASK_SINCE, serde_json::to_vec(&to_ask)?)
        .await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct New {
    since: u64,
    asked: u8,
}

/// This device was approved just now. The others tell it by themselves what they know, once each. If the
/// app is closed before it has read that, nobody says it again.
pub(crate) async fn has_just_come(client: &Client) -> Result<()> {
    let new = serde_json::to_vec(&New {
        since: now(),
        asked: 0,
    })?;
    client.state_store().set_custom_value(NEW, new).await?;
    Ok(())
}

/// So long they have for it.
const BY_THEMSELVES: u64 = 2 * 60 * 1000;
/// One with an older app never says that it's through.
const ASKS_WHEN_NEW: u8 = 4;

async fn ask_if_new(client: &Client) -> Result<()> {
    let store = client.state_store();
    let new = store.get_custom_value(NEW).await?;
    let Some(mut new) = new.and_then(|new| serde_json::from_slice::<New>(&new).ok()) else {
        return Ok(());
    };
    let waits = now().abs_diff(new.since);
    if new.asked >= ASKS_WHEN_NEW || waits > NOBODY_THERE {
        store.remove_custom_value(NEW).await?;
    } else if waits > BY_THEMSELVES * (u64::from(new.asked) + 1)
        && !trust::devices_to_tell(client).await?.is_empty()
    {
        note_absence(client, now().saturating_sub(LONG_AGO)).await?;
        new.asked += 1;
        store
            .set_custom_value(NEW, serde_json::to_vec(&new)?)
            .await?;
    }
    Ok(())
}

/// Ask the user's other devices, if that's still to be done.
pub(crate) async fn ask_what_happened(client: &Client) -> Result<()> {
    ask_if_new(client).await?;
    let store = client.state_store();
    let Some(since) = store.get_custom_value(ASK_SINCE).await? else {
        return Ok(());
    };
    let mut to_ask: ToAsk = serde_json::from_slice(&since)?;
    let devices = trust::devices_to_tell(client).await?;
    let left = devices
        .iter()
        .filter(|device| !to_ask.asked.contains(&devices::mark(device)));
    let left: Vec<_> = left.collect();
    if devices.is_empty() && to_ask.waits_for_somebody(now()) {
        return Ok(());
    }
    if !left.is_empty() && to_ask.tries < ASKS {
        let ask = Ask {
            since: to_ask.since,
        };
        let missed = send_as(client, left.clone(), ASK, &ask).await?;
        let reached = left
            .iter()
            .filter(|device| !missed.iter().any(|id| id == device.device_id()));
        to_ask
            .asked
            .extend(reached.map(|device| devices::mark(device)));
        to_ask.tries += 1;
        if !missed.is_empty() {
            // Those again next time, but not the others, who would answer with everything once more.
            store
                .set_custom_value(ASK_SINCE, serde_json::to_vec(&to_ask)?)
                .await?;
            return Ok(());
        }
    }
    store.remove_custom_value(ASK_SINCE).await?;
    Ok(())
}

/// How often one that isn't reached is asked.
const ASKS: u8 = 20;
/// For so long it goes on looking for one to ask.
const NOBODY_THERE: u64 = 7 * DAY;

#[derive(Serialize, Deserialize)]
struct ToAsk {
    since: u64,
    /// The marks of those that were.
    asked: BTreeSet<String>,
    tries: u8,
    /// When it was written down, by the clock here.
    #[serde(default)]
    noted: u64,
}

impl ToAsk {
    fn anew(before: Option<Self>, since: u64, now: u64) -> Self {
        Self {
            since: before.map_or(since, |before| before.since.min(since)),
            asked: BTreeSet::new(),
            tries: 0,
            noted: now,
        }
    }

    /// If there's no other device: maybe the server doesn't show them right now.
    fn waits_for_somebody(&self, now: u64) -> bool {
        now.abs_diff(self.noted) < NOBODY_THERE
    }
}

#[derive(Serialize, Deserialize)]
struct Ask {
    since: u64,
}

/// Another device of this user was away since then.
async fn answer(client: &Client, message: &ToDeviceMessage) -> Result<()> {
    let Some(by) = trust::own_device_of(client, message).await else {
        tracing::warn!("Somebody else asks what this user knows");
        return Ok(());
    };
    let Some(Ask { since }) = message.raw.get_field::<Ask>("content")? else {
        return Ok(());
    };
    // Their clocks differ a little, and what was just on its way then may never have come.
    let since = since.saturating_sub(DAY);
    let mut parts = all(client).await?;
    parts.extend(gone_since(client, since).await?);
    parts.push(Known::last());
    for part in parts {
        send(client, vec![&by], &part).await?;
    }
    Ok(())
}

/// The chats that this user deleted since then, and the messages that whoever wrote them deleted.
async fn gone_since(client: &Client, since: u64) -> Result<Vec<Known>> {
    let mut parts = Vec::new();
    for gone in in_parts(crate::gone::since(client, since).await?) {
        parts.push(Known {
            gone,
            ..Known::default()
        });
    }
    if let (Some(cache), Ok(at)) = (client.event_cache(), since.try_into()) {
        for room in client.joined_rooms() {
            let at = MilliSecondsSinceUnixEpoch(at);
            let deletions = cache.deletions_since(&room, at).await.map_err(internal)?;
            for some in deletions.chunks(DELETIONS_AT_ONCE) {
                parts.push(Known {
                    deletions: BTreeMap::from([(room.room_id().to_owned(), some.to_vec())]),
                    ..Known::default()
                });
            }
        }
    }
    Ok(parts)
}

async fn said_about_receipts(client: &Client) -> Result<Option<Receipts>> {
    let said = client.state_store().get_custom_value(RECEIPTS).await?;
    Ok(said.map(|said| serde_json::from_slice(&said)).transpose()?)
}

/// Nothing if nobody has said it on any device yet.
pub(crate) async fn receipts(client: &Client) -> Result<Option<bool>> {
    Ok(said_about_receipts(client).await?.map(|said| said.on))
}

pub(crate) async fn set_receipts(client: &Client, on: bool) -> Result<()> {
    let receipts = Receipts { on, at: there() };
    let known = serde_json::to_vec(&receipts)?;
    client
        .state_store()
        .set_custom_value(RECEIPTS, known)
        .await?;
    let store = client.state_store();
    store.set_custom_value(RECEIPTS_UNHEARD, vec![1]).await?;
    tell_about_receipts(client).await
}

/// Until all of them have it. Without a connection none does, and they'd go on as before.
pub(crate) async fn tell_about_receipts(client: &Client) -> Result<()> {
    let store = client.state_store();
    if store.get_custom_value(RECEIPTS_UNHEARD).await?.is_none() {
        return Ok(());
    }
    let receipts = said_about_receipts(client).await?;
    let known = Known {
        receipts,
        ..Known::default()
    };
    let devices = trust::devices_to_tell(client).await?;
    let missed = match devices.is_empty() {
        true => Vec::new(),
        false => send(client, devices.iter().collect(), &known).await?,
    };
    let now = said_about_receipts(client).await?;
    if missed.is_empty() && now.map(|now| now.at) == receipts.map(|said| said.at) {
        store.remove_custom_value(RECEIPTS_UNHEARD).await?;
    }
    Ok(())
}

/// Those that didn't get all of it.
///
/// The server knows what the user deleted before that, and only the older devices know that it was. It could
/// show it to the new one.
async fn tell(client: &Client, devices: &[&Device]) -> Result<BTreeSet<OwnedDeviceId>> {
    let mut missed = BTreeSet::new();
    let mut parts = all(client).await?;
    parts.extend(gone_since(client, now().saturating_sub(LONG_AGO)).await?);
    parts.push(Known::last());
    for part in parts {
        let mut there = Vec::new();
        for device in devices {
            // It can have been removed since the last part.
            if !devices::is_out(client, device.user_id(), device.device_id()).await {
                there.push(*device);
            }
        }
        missed.extend(send(client, there, &part).await?);
    }
    Ok(missed)
}

/// Those that it didn't reach.
async fn send(client: &Client, devices: Vec<&Device>, known: &Known) -> Result<Vec<OwnedDeviceId>> {
    send_as(client, devices, KIND, known).await
}

async fn send_as(
    client: &Client,
    devices: Vec<&Device>,
    kind: &str,
    content: &impl Serialize,
) -> Result<Vec<OwnedDeviceId>> {
    let content: Raw<AnyToDeviceEventContent> = Raw::new(content)?.cast_unchecked();
    let strategy = CollectStrategy::IdentityBasedStrategy;
    let missed = client
        .encryption()
        .encrypt_and_send_raw_to_device(devices, kind, content, strategy)
        .await?;
    if !missed.is_empty() {
        tracing::warn!(
            "{} devices don't hear what this one knows yet",
            missed.len()
        );
    }
    Ok(missed.into_iter().map(|(_, device)| device).collect())
}

/// The user went on with somebody's new identity here, so all their devices do.
pub(crate) async fn tell_about(client: &Client, user: &UserId) -> Result<()> {
    let identity = client.encryption().get_user_identity(user).await?;
    let identity = identity.filter(|identity| !identity.needs_approval());
    let Some(name) = identity.and_then(|identity| identity.fingerprint()) else {
        return Ok(());
    };
    let devices = trust::devices_to_tell(client).await?;
    if devices.is_empty() {
        return Ok(());
    }
    let known = Known {
        people: Who::from([(user.to_owned(), name)]),
        ..Known::default()
    };
    send(client, devices.iter().collect(), &known).await?;
    Ok(())
}

/// As whom another device of this user knows people.
pub(crate) async fn load(client: &Client) -> Result<Who> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    let saved = saved.map(|saved| serde_json::from_slice(&saved));
    Ok(saved.transpose()?.unwrap_or_default())
}

/// More people than anybody knows. The device that says it can be the one that is about to be removed,
/// and this is read whenever something is sent.
const MOST_PEOPLE: usize = 10_000;

fn take_in_people(all: &mut Who, more: Who) {
    for (user, name) in more {
        let is_known = all.contains_key(&user);
        if name.len() <= 100 && (is_known || all.len() < MOST_PEOPLE) {
            all.insert(user, name);
        }
    }
}

/// This device can have seen somebody else first where another one knows better. From then on that's
/// somebody new, whom the user hasn't accepted. To be called when either comes: what the other one knows, or
/// what the server shows.
pub(crate) async fn compare(client: &Client, people: &[OwnedUserId]) -> Result<()> {
    let told = load(client).await?;
    let known: Vec<_> = people
        .iter()
        .filter_map(|user| Some((user, told.get(user)?)))
        .collect();
    for (user, name) in &known {
        if client.encryption().know_as(user, name).await? {
            tracing::warn!("The server showed this device somebody else for {user}");
        }
    }
    let known: Vec<_> = known.into_iter().map(|(user, _)| user.clone()).collect();
    let_in::unlearn(client, &known).await
}

/// What the page has to hear about.
#[derive(Default)]
struct News {
    people: Vec<OwnedUserId>,
    receipts: Option<bool>,
    gone: bool,
}

async fn hear(active: &Active, message: ToDeviceMessage) -> Result<News> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let client = &active.client;
    let Some(by) = trust::own_device_of(client, &message).await else {
        tracing::warn!("Somebody else says what this user knows");
        return Ok(News::default());
    };
    let Some(known) = message.raw.get_field::<Known>("content")? else {
        return Ok(News::default());
    };
    let mut news = News::default();
    let people: Vec<_> = known.people.keys().cloned().collect();
    if !people.is_empty() {
        let _turn = TURN.lock().await;
        let mut all = load(client).await?;
        take_in_people(&mut all, known.people);
        let all = serde_json::to_vec(&all)?;
        client.state_store().set_custom_value(KEY, all).await?;
        compare(client, &people).await?;
    }
    if !known.out.is_empty() {
        devices::are_out(active, known.out).await?;
    }
    if let Some(name) = &known.distrusted {
        devices::distrust_key(client, name).await?;
    }
    if !known.devices.is_empty() {
        devices::heard(active, devices::mark(&by), known.devices).await?;
    }
    if !known.blocked.is_empty() {
        blocked::hear(active, &known.blocked).await?;
    }
    for (room, with) in known.with {
        rooms::hear_with(client, &room, &with).await?;
    }
    for (room, group) in known.groups {
        let_in::hear(client, &room, group).await?;
    }
    for (room, said) in known.timers {
        timer::hear(client, &room, said).await?;
    }
    if let Some(said) = known.receipts {
        let before = said_about_receipts(client).await?;
        // The clock of a device that is ahead doesn't settle it for good.
        let said = Receipts {
            at: said.at.min(there()),
            ..said
        };
        if before.is_none_or(|before| before.at < said.at) {
            let saved = serde_json::to_vec(&said)?;
            let store = client.state_store();
            store.set_custom_value(RECEIPTS, saved).await?;
            news.receipts = Some(said.on);
        }
    }
    // Of others there's nothing here that has to go.
    let gone = known.gone.into_iter();
    let gone: Vec<_> = gone
        .filter(|(room, _)| client.get_room(room).is_some())
        .collect();
    if !gone.is_empty() {
        active.note_what_is_gone(gone).await?;
        news.gone = true;
    }
    if let Some(cache) = client.event_cache() {
        for (room, deletions) in known.deletions {
            let Some(room) = client.get_room(&room) else {
                continue;
            };
            for deletion in deletions {
                let heard = cache.hear_of_deletion(&room, deletion).await;
                heard.map_err(internal)?;
            }
        }
    }
    if known.last {
        client.state_store().remove_custom_value(NEW).await?;
    }
    news.people = people;
    Ok(news)
}

impl Engine {
    pub(crate) fn hear_what_is_known(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        let kinds = vec![KIND.into(), ASK.into()];
        let messages = active.client.subscribe_to_custom_to_device_messages(kinds);
        active.spawn(async move {
            let mut messages = pin!(messages);
            while let Some(message) = messages.next().await {
                let Some(active) = account.upgrade() else {
                    return;
                };
                let kind = message.raw.get_field::<String>("type").ok().flatten();
                if kind.as_deref() == Some(ASK) {
                    if let Err(error) = answer(&active.client, &message).await {
                        tracing::warn!("Didn't tell another device what it missed: {error}");
                    }
                    continue;
                }
                match hear(&active, message).await {
                    Ok(news) => {
                        if !news.people.is_empty() {
                            engine.emit("trust.identities", json!({ "people": news.people }));
                        }
                        if let Some(on) = news.receipts {
                            engine.emit("account.receipts", json!({ "on": on }));
                        }
                        if news.gone {
                            engine.look_for_deleted(&active).await;
                        }
                    }
                    Err(error) => {
                        tracing::warn!("Didn't note what another device knows: {error}");
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::UserId;

    use super::*;

    #[test]
    fn a_second_absence_is_asked_about_too() {
        let asked = |asked: &[&str]| asked.iter().map(ToString::to_string).collect();
        let mut first = ToAsk::anew(None, 10 * DAY, 50 * DAY);
        assert!(first.waits_for_somebody(51 * DAY));
        assert!(!first.waits_for_somebody(58 * DAY));
        (first.asked, first.tries) = (asked(&["phone"]), 7);
        let second = ToAsk::anew(Some(first), 52 * DAY, 90 * DAY);
        assert_eq!((second.since, second.tries), (10 * DAY, 0));
        assert!(second.asked.is_empty(), "the phone's answer may be gone");
        assert!(second.waits_for_somebody(91 * DAY));
    }

    #[test]
    fn what_is_known_goes_in_parts_and_all_of_it() {
        let all: BTreeMap<_, _> = (0..2 * AT_ONCE + 1).map(|one| (one, ())).collect();
        let parts = in_parts(all.clone());
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|part| part.len() <= AT_ONCE));
        assert_eq!(parts.into_iter().flatten().collect::<BTreeMap<_, _>>(), all);
        assert!(in_parts(BTreeMap::<u8, u8>::new()).is_empty());

        // About the longest that somebody's address and fingerprint get here.
        let people = (0..AT_ONCE).map(|number| {
            let user = format!("@somebody{number:050}:152-67-174-226.sslip.io");
            (UserId::parse(user).unwrap(), "f".repeat(64))
        });
        let known = Known {
            people: people.collect(),
            ..Known::default()
        };
        assert!(serde_json::to_string(&known).unwrap().len() < 45_000);
    }
}
