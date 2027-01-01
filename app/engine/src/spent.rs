//! Keys that open nothing any more.
//!
//! The server had every message, sealed, and could have kept it. So a message that was deleted, or
//! has disappeared, isn't gone for whoever has such a copy and gets hold of this device: its key is
//! still here, and in the backup. One key opens up to a hundred messages of one day, and it has to
//! stay as long as one of them is there. After that it goes.
//!
//! Losing a key that is still needed would be worse than keeping one for too long. So one goes only
//! when nothing here has needed it for two days by the server's clock, and only from chats that are
//! here from their first message to their newest.
//!
//! And a key whose messages the server has deleted goes from the backup only. It stays here as long as they do, but no
//! other device can get them any more.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room, RoomState,
    room::MessagesOptions,
    ruma::{
        OwnedEventId, OwnedRoomId, RoomId, events::ignored_user_list::IgnoredUserListEventContent,
        serde::Raw, uint,
    },
};
use matrix_sdk_ui::sync_service::State;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Active, Engine, Result, disappearing};

const STORE_KEY: &[u8] = b"nacre.spent_keys";
/// Whoever sends uses a key for one day at most.
const SPARE: u64 = 2 * 24 * 60 * 60 * 1000;
/// After the start everything that came meanwhile has to get here first.
const FIRST: Duration = Duration::from_secs(2 * 60);
const EVERY: Duration = Duration::from_secs(12 * 60 * 60);

/// What is known of the keys of one chat. Each has a value of its own, written when that chat is done: in two years
/// there are a hundred thousand keys, and the app is locked or closed long before all have been looked at.
#[derive(Default, Serialize, Deserialize)]
struct Chat {
    /// When it was looked for the last time. All times are the server's, in milliseconds since 1970.
    looked: u64,
    /// Since when a key wasn't needed.
    keys: BTreeMap<String, u64>,
    needed_by: Needs,
    /// Those that were taken out of the backup, because the server has none of their messages any more.
    #[serde(default)]
    left_out: BTreeSet<String>,
    /// The name of that backup. Another device that doesn't know better can have put them into a new one.
    #[serde(default)]
    left_out_of: Option<String>,
}

/// A message for each key that still needs it. As long as that one is there, nothing else has to be looked at.
type Needs = BTreeMap<String, OwnedEventId>;

/// When all chats were done for the last time. Earlier versions had everything in here.
#[derive(Default, Serialize, Deserialize)]
struct Spent {
    looked: u64,
    #[serde(default, skip_serializing)]
    keys: BTreeMap<OwnedRoomId, BTreeMap<String, u64>>,
    #[serde(default, skip_serializing)]
    needed_by: BTreeMap<OwnedRoomId, Needs>,
}

const DAY: u64 = 24 * 60 * 60 * 1000;
/// So many go from the backup each time that it's looked at, twice a day. It takes a few questions to the server for each.
const LEFT_OUT_AT_ONCE: usize = 500;
/// The same for chats that aren't here. One person can send 1440 of them a day.
const UNKNOWN_AT_ONCE: usize = 2000;

/// Whether the server has deleted all that a key opens, if that was last needed for a message from then.
///
/// Whoever sends uses a key for one day at most, and the server deletes once a day. A server that says less than a
/// month isn't taken at its word: this can't be undone, and it may say something else tomorrow.
fn is_gone_there(newest: u64, now: u64, days: u32) -> bool {
    // So that a test doesn't take a month.
    #[cfg(debug_assertions)]
    if let Ok(short) = std::env::var("NACRE_LEAVE_OUT_KEYS") {
        return now.saturating_sub(newest) > short.parse().unwrap_or(u64::MAX);
    }
    now.saturating_sub(newest) > (u64::from(days.max(30)) + 3) * DAY
}

/// Keys of chats that aren't here, and since when, by [`crate::clock::written_down`]. They come before the invitation
/// does. But anybody can send keys of chats that there never were, and each of them would stay for good, here and in
/// the backup.
const UNKNOWN_KEY: &[u8] = b"nacre.unknown_rooms";
/// By then the server has deleted what they open.
const UNKNOWN_FOR: u64 = 33 * DAY;
fn unknown_for(kept: Option<u32>) -> u64 {
    // So that a test doesn't take a month.
    #[cfg(debug_assertions)]
    if let Ok(short) = std::env::var("NACRE_UNKNOWN_KEYS") {
        return short.parse().unwrap_or(UNKNOWN_FOR);
    }
    UNKNOWN_FOR.max((u64::from(kept.unwrap_or(0)) + 3) * DAY)
}

const MOST_UNKNOWN: usize = 20_000;
static UNKNOWN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

type Unknown = BTreeMap<OwnedRoomId, u64>;

/// The keys of chats that somebody was asked into, and since when each is known.
const INVITED_KEY: &[u8] = b"nacre.keys_of_invitations";
type Invited = BTreeMap<OwnedRoomId, BTreeMap<String, u64>>;

async fn invited(client: &Client) -> Result<Invited> {
    let saved = crate::error::kept(client, INVITED_KEY).await?;
    Ok(saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default())
}

/// Returns those that there's no room left for: whose first key came longest ago. A new one can be the key of an
/// invitation that is about to come.
async fn note_unknown(
    client: &Client,
    rooms: BTreeSet<OwnedRoomId>,
) -> Result<BTreeSet<OwnedRoomId>> {
    let _turn = UNKNOWN.lock().await;
    let mut all: Unknown = saved(client, UNKNOWN_KEY).await;
    let (before, now) = (all.len(), crate::clock::written_down());
    for room in rooms {
        all.entry(room).or_insert(now);
    }
    if all.len() == before {
        return Ok(BTreeSet::new());
    }
    let too_many = take_oldest(&mut all, MOST_UNKNOWN);
    save(client, UNKNOWN_KEY, &all).await?;
    Ok(too_many)
}

fn take_oldest(all: &mut Unknown, most: usize) -> BTreeSet<OwnedRoomId> {
    let mut by_age: Vec<_> = all
        .iter()
        .map(|(room, since)| (*since, room.clone()))
        .collect();
    by_age.sort_unstable();
    by_age.truncate(all.len().saturating_sub(most));
    let oldest: BTreeSet<_> = by_age.into_iter().map(|(_, room)| room).collect();
    all.retain(|room, _| !oldest.contains(room));
    oldest
}

/// How long a key stays, and how long to wait before the first look and between two of them.
fn times() -> (u64, Duration, Duration) {
    // So that a test doesn't take two days.
    #[cfg(debug_assertions)]
    if let Some(short) = std::env::var("NACRE_SPARE_KEYS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        let often = Duration::from_millis(short);
        return (short, often, often);
    }
    (SPARE, FIRST, EVERY)
}

fn key(room: &RoomId) -> Vec<u8> {
    format!("nacre.spent_keys {room}").into_bytes()
}

async fn saved<T: Default + DeserializeOwned>(client: &Client, key: &[u8]) -> T {
    let saved = client.state_store().get_custom_value(key).await;
    let saved = saved.ok().flatten();
    saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default()
}

async fn save(client: &Client, key: &[u8], what: &impl Serialize) -> Result<()> {
    let store = client.state_store();
    store
        .set_custom_value(key, serde_json::to_vec(what)?)
        .await
        .map_err(disappearing::internal)?;
    Ok(())
}

/// Nothing of a chat that went from this device.
pub(crate) async fn forget(client: &Client, room: &RoomId) {
    let _ = client.state_store().remove_custom_value(&key(room)).await;
}

/// Gives each chat what an earlier version knew of it.
async fn divide(client: &Client, mut all: Spent) -> Result<Spent> {
    if all.keys.is_empty() && all.needed_by.is_empty() {
        return Ok(all);
    }
    for room in client.rooms() {
        let id = room.room_id();
        let one = Chat {
            looked: 0,
            keys: all.keys.remove(id).unwrap_or_default(),
            needed_by: all.needed_by.remove(id).unwrap_or_default(),
            ..Chat::default()
        };
        if !one.keys.is_empty() || !one.needed_by.is_empty() {
            save(client, &key(id), &one).await?;
        }
    }
    save(client, STORE_KEY, &all).await?;
    Ok(all)
}

/// Whether somebody could still want to open this.
///
/// The app closes more with the key than messages: that somebody has another name, that messages disappear from now on,
/// who was taken out, that it rings, and reactions. Nobody reads these here once more, and another device of this user
/// only gets them as long as the server has them. Otherwise one of them would keep the key of everything that
/// disappeared beside it for ever.
fn needs_its_key<T>(event: &Raw<T>, is_gone_there: impl Fn(u64) -> bool) -> bool {
    let kind = event.get_field::<String>("type").ok().flatten();
    let kind = kind.unwrap_or_default();
    let is_deleted = disappearing::is_deleted(event);
    let is_beside = kind.starts_with("io.github.orion2809.") || kind.contains("rtc.");
    if is_beside || kind == "m.reaction" && is_deleted {
        let at = event.get_field::<u64>("origin_server_ts").ok().flatten();
        return !is_gone_there(at.unwrap_or(0));
    }
    !is_deleted
}

/// The keys of a chat that no message on this device needs, none if that can't be said, because messages may be
/// missing here. And when the newest message is from that each of the others opens.
async fn unneeded(
    room: &Room,
    before: &Needs,
    needed_by: &mut Needs,
    is_gone_there: impl Fn(u64) -> bool,
) -> Result<(Vec<String>, BTreeMap<String, u64>)> {
    let client = room.client();
    let keys = client.encryption().room_keys_here(room.room_id()).await?;
    let Some(cache) = client.event_cache().filter(|_| !keys.is_empty()) else {
        return Ok(Default::default());
    };
    let has_gaps = cache.has_gaps(room.room_id()).await;
    let is_sure = !has_gaps.map_err(disappearing::internal)? && !has_blocked(room).await?;
    let (mut unneeded, mut newest) = (Vec::new(), BTreeMap::new());
    let when = |event: &matrix_sdk::deserialized_responses::TimelineEvent| {
        event.timestamp().map(|at| u64::from(at.get()))
    };
    for key in keys {
        let id = room.room_id();
        if let Some(needs) = before.get(&key)
            && let Some(event) = disappearing::on_this_device(room, needs).await
            && needs_its_key(event.raw(), &is_gone_there)
        {
            newest.extend(when(&event).map(|at| (key.clone(), at)));
            needed_by.insert(key, needs.clone());
            continue;
        }
        let events = cache.stored_events_of_session(id, &key).await;
        let events = events.map_err(disappearing::internal)?;
        // The newest one stays the longest.
        let needs = events
            .iter()
            .filter(|event| needs_its_key(event.raw(), &is_gone_there))
            .max_by_key(|event| event.timestamp());
        match needs {
            Some(event) => {
                newest.extend(when(event).map(|at| (key.clone(), at)));
                if let Some(event) = event.event_id() {
                    needed_by.insert(key, event.to_owned());
                }
            }
            None if is_sure => unneeded.push(key),
            None => (),
        }
        // It's in no hurry, and a phone has other things to do.
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok((unneeded, newest))
}

/// Whether the newest event that the server has is here, too.
async fn is_up_to_date(room: &Room) -> Result<bool> {
    let mut newest = MessagesOptions::backward();
    newest.limit = uint!(1);
    let newest = room.messages(newest).await?.chunk;
    let Some(id) = newest.first().and_then(|event| event.event_id()) else {
        return Ok(false);
    };
    Ok(disappearing::on_this_device(room, &id).await.is_some())
}

/// What a blocked person changes isn't here, and is looked for when they're unblocked.
async fn has_blocked(room: &Room) -> Result<bool> {
    let list = room
        .client()
        .account()
        .account_data::<IgnoredUserListEventContent>()
        .await?;
    let Some(list) = list.map(|list| list.deserialize()).transpose()? else {
        return Ok(false);
    };
    for user in list.ignored_users.keys() {
        if room.get_member_no_sync(user).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Active {
    async fn drop_keys(&self, room: &RoomId, keys: &[String]) -> Result<()> {
        let encryption = self.client.encryption();
        for key in keys {
            let _turn = self.backup.lock().await;
            encryption
                .symmetric_backup()
                .forget_session(room, key)
                .await?;
            encryption.forget_room_key(room, key).await?;
        }
        Ok(())
    }

    /// Notes that these chats aren't here, though there are keys of them. Nobody has that many chats to come, and what
    /// isn't noted would never go again.
    pub(crate) async fn note_unknown(&self, rooms: BTreeSet<OwnedRoomId>) -> Result<()> {
        for room in note_unknown(&self.client, rooms).await? {
            if self.client.get_room(&room).is_none() {
                let keys = self.client.encryption().room_keys_sent_here(&room).await?;
                self.drop_keys(&room, &keys).await?;
            }
        }
        Ok(())
    }

    /// Somebody who is asked into a chat gets its keys from then on, and nothing tells when one of them opens nothing any
    /// more. So it's noted when each was seen first. To be called before such a chat goes, too: the keys go from here
    /// with it, and nobody would know which ones to take out of the backup.
    pub(crate) async fn note_keys_of_invitation(&self, room: &RoomId) -> Result<()> {
        let keys = self.client.encryption().room_keys_sent_here(room).await?;
        let _turn = UNKNOWN.lock().await;
        let mut all: Invited = invited(&self.client).await?;
        let now = crate::clock::written_down();
        let known = all.entry(room.to_owned()).or_default();
        let before = known.len();
        for key in keys {
            if known.len() < UNKNOWN_AT_ONCE {
                known.entry(key).or_insert(now);
            }
        }
        if known.len() != before {
            save(&self.client, INVITED_KEY, &all).await?;
        }
        Ok(())
    }

    /// The server has nothing any more that these keys of invitations open, whether somebody has said yes, no or nothing.
    async fn drop_keys_of_invitations(&self, now: u64, kept: Option<u32>) -> Result<()> {
        for room in self.client.invited_rooms() {
            // They were in it before, and can read that as long as they like.
            if crate::gone::has_messages(&room).await {
                continue;
            }
            self.note_keys_of_invitation(room.room_id()).await?;
        }
        let all = {
            let _turn = UNKNOWN.lock().await;
            invited(&self.client).await?
        };
        let (mut done, mut left) = (Invited::new(), UNKNOWN_AT_ONCE);
        for (room, keys) in all {
            let here = self.client.get_room(&room);
            let gone = match here.map(|room| room.state()) {
                // They came. What its messages need is looked at like that of every chat.
                Some(RoomState::Joined) => keys,
                Some(RoomState::Left | RoomState::Banned) => {
                    // One that is being turned down right now goes from the list in a moment, and its keys count on.
                    match self.client.get_room(&room) {
                        Some(there) if crate::gone::has_messages(&there).await => keys,
                        _ => continue,
                    }
                }
                // It may keep them for good, and they can still accept.
                Some(RoomState::Invited) if kept.is_none() => continue,
                _ => {
                    let mut old = keys;
                    old.retain(|_, since| now.saturating_sub(*since) > unknown_for(kept));
                    let some: Vec<_> = old.keys().take(left).cloned().collect();
                    old.retain(|key, _| some.contains(key));
                    left -= some.len();
                    self.drop_keys(&room, &some).await?;
                    old
                }
            };
            done.insert(room, gone);
        }
        let _turn = UNKNOWN.lock().await;
        let mut all = invited(&self.client).await?;
        for (room, gone) in done {
            if let Some(keys) = all.get_mut(&room) {
                keys.retain(|key, _| !gone.contains_key(key));
            }
        }
        all.retain(|room, keys| !keys.is_empty() || self.client.get_room(room).is_some());
        save(&self.client, INVITED_KEY, &all).await
    }

    async fn drop_unknown_keys(&self, now: u64, kept: Option<u32>) -> Result<()> {
        let all: Unknown = saved(&self.client, UNKNOWN_KEY).await;
        // Those go in another way.
        let deleted = self.chats_whose_keys_go().await;
        let encryption = self.client.encryption();
        let (mut done, mut left) = (BTreeSet::new(), UNKNOWN_AT_ONCE);
        for (room, since) in all {
            if self.client.get_room(&room).is_some() || deleted.contains(&room) {
                done.insert(room);
                continue;
            }
            if now.saturating_sub(since) <= unknown_for(kept) || left == 0 {
                continue;
            }
            // What this device got from the backup may be of a chat that the server keeps to itself.
            let keys = encryption.room_keys_sent_here(&room).await?;
            let some = keys.len().min(left);
            self.drop_keys(&room, &keys[..some]).await?;
            left -= some;
            if some == keys.len() {
                done.insert(room);
            }
        }
        if !done.is_empty() {
            // Others can have come meanwhile. That took its time.
            let _turn = UNKNOWN.lock().await;
            let mut all: Unknown = saved(&self.client, UNKNOWN_KEY).await;
            all.retain(|room, _| !done.contains(room));
            save(&self.client, UNKNOWN_KEY, &all).await?;
        }
        Ok(())
    }

    /// `kept` is for how many days the server keeps messages, if it deletes them.
    async fn drop_spent_keys(&self, spare: u64, every: Duration, kept: Option<u32>) -> Result<()> {
        // Only the server's clock counts. One that is set by hand could end two days at once.
        let Some(now) = crate::clock::there_for_sure() else {
            return Ok(());
        };
        // And not alone: one that goes back for a moment could make two days of a minute, and the keys would be gone
        // before the messages come that it holds back.
        let today = crate::clock::written_down().max(now);
        let now = now.min(crate::clock::surely_now());
        let encryption = self.client.encryption();
        // So that a chat which was done today isn't looked at again after a break.
        let is_done = |looked: u64| (looked..looked + every.as_millis() as u64).contains(&now);
        let all = saved::<Spent>(&self.client, STORE_KEY).await;
        // A phone breaks its connection many times a day, and there can be thousands of keys.
        if is_done(all.looked) {
            return Ok(());
        }
        if let Err(error) = self.drop_unknown_keys(now, kept).await {
            tracing::info!("Keys of chats that aren't here stay for now: {error}");
        }
        if let Err(error) = self.drop_keys_of_invitations(now, kept).await {
            tracing::info!("Keys of invitations stay for now: {error}");
        }
        let mut all = divide(&self.client, all).await?;
        let backup = encryption.symmetric_backup().version().await?;
        let mut left = LEFT_OUT_AT_ONCE;
        for room in self.client.rooms() {
            // One that this user left, or that somebody else ended, can still be read here.
            let is_over = matches!(room.state(), RoomState::Left | RoomState::Banned);
            if room.state() != RoomState::Joined && !is_over {
                continue;
            }
            let id = room.room_id();
            let before = saved::<Chat>(&self.client, &key(id)).await;
            if is_done(before.looked) {
                continue;
            }
            let mut spent = Chat {
                looked: now,
                left_out_of: backup.clone(),
                ..Chat::default()
            };
            // A server that doesn't say for how long it keeps messages keeps them for a month, like most.
            let gone = |at| is_gone_there(at, now, kept.unwrap_or(0));
            let looked = unneeded(&room, &before.needed_by, &mut spent.needed_by, gone).await;
            let (unneeded, newest) = match looked {
                Ok(unneeded) => unneeded,
                Err(error) => {
                    tracing::warn!("Couldn't look for keys that open nothing: {error}");
                    continue;
                }
            };
            let mut left_out = before.left_out;
            left_out.retain(|key| before.left_out_of == backup && newest.contains_key(key));
            for (key, newest) in &newest {
                if left == 0 || left_out.contains(key) {
                    continue;
                }
                if kept.is_some_and(|days| is_gone_there(*newest, now, days)) {
                    left -= 1;
                    let _turn = self.backup.lock().await;
                    match encryption.symmetric_backup().leave_out(id, key).await {
                        Ok(()) => drop(left_out.insert(key.clone())),
                        Err(error) => {
                            tracing::info!("An old key stays in the backup for now: {error}");
                            left = 0;
                        }
                    }
                }
            }
            spent.left_out = left_out;
            // Nothing more comes there.
            let mut up_to_date = is_over.then_some(true);
            for key in unneeded {
                let since = before.keys.get(&key);
                let since = since.copied().unwrap_or(today).min(today);
                if now.saturating_sub(since) >= spare {
                    if up_to_date.is_none() {
                        up_to_date = Some(is_up_to_date(&room).await.unwrap_or(false));
                    }
                    if up_to_date == Some(true) {
                        // From the backup first. It's found again as long as it's here.
                        let _turn = self.backup.lock().await;
                        let backup = encryption.symmetric_backup();
                        match backup.forget_session(id, &key).await {
                            Ok(()) => {
                                encryption.forget_room_key(id, &key).await?;
                                continue;
                            }
                            Err(error) => {
                                tracing::info!("A key stays in the backup for now: {error}");
                            }
                        }
                    }
                }
                spent.keys.insert(key, since);
            }
            save(&self.client, &key(id), &spent).await?;
        }
        all.looked = now;
        save(&self.client, STORE_KEY, &all).await
    }
}

impl Engine {
    pub(crate) fn watch_unknown_keys(&self, active: &Arc<Active>) {
        let (client, weak) = (active.client.clone(), Arc::downgrade(active));
        active.spawn(async move {
            let Some(keys) = client.encryption().room_keys_received_stream().await else {
                return;
            };
            let mut keys = std::pin::pin!(keys);
            while let Some(came) = keys.next().await {
                // Too many at once: the next ones of these chats are noted.
                let Ok(came) = came else { continue };
                let unknown: BTreeSet<_> = (came.into_iter())
                    .map(|key| key.room_id)
                    .filter(|room| client.get_room(room).is_none())
                    .collect();
                if unknown.is_empty() {
                    continue;
                }
                let Some(active) = weak.upgrade() else { return };
                if let Err(error) = active.note_unknown(unknown).await {
                    tracing::info!("Keys without a chat stay, or aren't noted: {error}");
                }
            }
        });
    }

    pub(crate) fn watch_spent_keys(&self, active: &Arc<Active>) {
        let weak = Arc::downgrade(active);
        let engine = self.clone();
        let mut state = active.sync.state();
        active.spawn(async move {
            let (spare, first, every) = times();
            let mut wait = first;
            loop {
                while !matches!(state.get(), State::Running) {
                    if state.next().await.is_none() {
                        return;
                    }
                }
                // Without a break in the connection since then, everything is here.
                let broken = async { while let Some(State::Running) = state.next().await {} };
                if tokio::time::timeout(wait, broken).await.is_ok() {
                    wait = first;
                    continue;
                }
                let Some(active) = weak.upgrade() else { return };
                let kept = engine.server_kept(&active).await;
                if let Err(error) = active.drop_spent_keys(spare, every, kept).await {
                    tracing::warn!("Keys that open nothing stay for now: {error}");
                }
                wait = every;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::serde::Raw;
    use serde_json::{Value, json};

    use super::{DAY, Unknown, is_gone_there, needs_its_key, take_oldest};

    #[test]
    fn keys_of_chats_that_never_were_push_out_no_new_ones() {
        let room = |at: u64| matrix_sdk::ruma::RoomId::parse(format!("!{at}:x")).unwrap();
        let mut all: Unknown = (0..30).map(|at| (room(at), 100 - at)).collect();
        let gone = take_oldest(&mut all, 28);
        assert_eq!(gone, [room(28), room(29)].into());
        assert_eq!(all.len(), 28);
        assert!(take_oldest(&mut all, 28).is_empty());
        assert!(all.contains_key(&room(0)));
    }

    #[test]
    fn what_stands_beside_the_messages_keeps_no_key_for_ever() {
        let now = 1000 * DAY;
        let needs = |kind: &str, at: u64, content: Value| {
            let event = json!({ "type": kind, "origin_server_ts": at, "content": content });
            let event: Raw<Value> = Raw::new(&event).unwrap();
            needs_its_key(&event, |at| is_gone_there(at, now, 30))
        };
        let (gone, there) = (json!({}), json!({ "body": "Yes" }));
        let (new, old) = (now - DAY, now - 40 * DAY);
        for kind in ["m.room.message", "m.room.encrypted", "m.reaction"] {
            assert!(needs(kind, old, there.clone()), "{kind}");
        }
        assert!(!needs("m.room.message", new, gone.clone()));
        assert!(needs("m.reaction", new, gone.clone()));
        assert!(!needs("m.reaction", old, gone));
        for kind in [
            "io.github.orion2809.new_timer",
            "org.matrix.msc4075.rtc.notification",
        ] {
            assert!(needs(kind, new, there.clone()), "{kind}");
            assert!(!needs(kind, old, there.clone()), "{kind}");
        }
    }

    #[test]
    fn a_key_stays_in_the_backup_while_the_server_has_a_message_for_it() {
        let now = 1000 * DAY;
        assert!(!is_gone_there(now - 30 * DAY, now, 30));
        assert!(!is_gone_there(now - 33 * DAY, now, 30));
        assert!(is_gone_there(now - 33 * DAY - 1, now, 30));
        assert!(!is_gone_there(now + DAY, now, 30));
        // A server that says one day, and a month again tomorrow.
        assert!(!is_gone_there(now - 20 * DAY, now, 1));
        assert!(!is_gone_there(now - 300 * DAY, now, 365));
    }

    mod order {
        use super::super::{BTreeMap, OwnedRoomId, RoomId, Unknown, take_oldest};
        use crate::dice::Dice;

        /// As in `note_unknown`: in however many pieces they come, the same ones are kept. Many have the same time.
        #[test]
        fn which_unknown_chats_are_kept_hangs_on_no_order() {
            const MOST: usize = 6;
            let mut dice = Dice(0x51ce_0071);
            for case in 0..2_000 {
                let some = 2 + dice.roll(14);
                let all: Vec<(OwnedRoomId, u64)> = (0..some)
                    .map(|one| {
                        let room = RoomId::parse(format!("!{one}:x")).unwrap();
                        (room, 1 + dice.roll(4))
                    })
                    .collect();
                let mut hears = || {
                    let mut known = Unknown::new();
                    let all = dice.shuffled(&all);
                    let at_once = 1 + dice.roll(4) as usize;
                    for some in all.chunks(at_once) {
                        for (room, since) in some {
                            known.entry(room.clone()).or_insert(*since);
                        }
                        let gone = take_oldest(&mut known, MOST);
                        assert!(gone.iter().all(|room| !known.contains_key(room)));
                    }
                    known
                };
                let first: BTreeMap<_, _> = hears();
                assert_eq!(first.len(), all.len().min(MOST));
                assert_eq!(first, hears(), "{case}: {all:?}");
            }
        }
    }
}
