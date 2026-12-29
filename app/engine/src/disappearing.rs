//! Messages that delete themselves.
//!
//! Every message carries its own time inside the encryption. When it's over,
//! the device that sent the message deletes it for everyone. If that device
//! stays offline, someone else who may delete it does so an hour later. All
//! devices stop showing it on time by themselves.

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_util::StreamExt;
use matrix_sdk::{
    Room,
    deserialized_responses::{EncryptionInfo, TimelineEvent},
    event_cache::RedecryptorReport,
    event_handler::RawEvent,
    ruma::{
        EventId, OwnedEventId, OwnedRoomId, RoomId,
        events::{relation::RelationType, room::message::OriginalSyncRoomMessageEvent},
        serde::Raw,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{Active, Engine, Error, Result};

/// Inside the encrypted message: seconds until it disappears.
pub(crate) const EXPIRES_IN: &str = "io.github.orion2809.expires_in";
/// Nobody waits longer than a year, and sums with it can't overflow.
pub(crate) const LONGEST: u64 = 366 * 24 * 60 * 60;
const STORE_KEY: &[u8] = b"nacre.disappearing";
/// How long the sender's own device has before others step in.
const GRACE: u64 = 60 * 60 * 1000;
const TRY_AGAIN: Duration = Duration::from_secs(30);
/// A message whose key took longer than this isn't new any more.
const LATEST: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Serialize, Deserialize)]
struct Ending {
    room: OwnedRoomId,
    /// Milliseconds since 1970.
    at: u64,
    own: bool,
    /// Someone took it back. This is the rest of that work, if it was cut short.
    #[serde(default)]
    taken_back: bool,
    /// The user heard that it didn't work. So it goes on only if the server did get it.
    #[serde(default)]
    if_begun: bool,
}

/// What is going to disappear, kept in the encrypted store.
#[derive(Default)]
pub(crate) struct Endings {
    list: tokio::sync::Mutex<Option<BTreeMap<OwnedEventId, Ending>>>,
    changed: tokio::sync::Notify,
    /// What someone is taking back right now.
    at_work: std::sync::Mutex<HashSet<OwnedEventId>>,
}

impl Endings {
    fn is_at_work(&self, id: &EventId) -> bool {
        self.at_work.lock().expect("not poisoned").contains(id)
    }
}

struct AtWork<'a>(&'a Endings, &'a EventId);

impl<'a> AtWork<'a> {
    fn on(endings: &'a Endings, id: &'a EventId) -> Self {
        let mut all = endings.at_work.lock().expect("not poisoned");
        all.insert(id.to_owned());
        Self(endings, id)
    }
}

impl Drop for AtWork<'_> {
    fn drop(&mut self) {
        self.0.at_work.lock().expect("not poisoned").remove(self.1);
    }
}

pub(crate) fn now() -> u64 {
    millis(SystemTime::now())
}

/// Since 1970.
pub(crate) fn millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_millis() as u64
}

/// The time of an event, for the interface. The server writes it, and one that
/// no calendar knows would stop the interface from drawing anything.
pub(crate) fn sane(at: u64) -> u64 {
    let now = crate::clock::there();
    // Clocks differ a little.
    if at > now + 24 * 60 * 60 * 1000 {
        now
    } else {
        at
    }
}

/// When this message disappears by the clock of this device, in milliseconds since 1970.
pub(crate) fn expires_at<T>(event: &Raw<T>) -> Option<u64> {
    let json: Value = event.deserialize_as_unchecked().ok()?;
    let seconds = json["content"][EXPIRES_IN].as_u64()?.min(LONGEST);
    let end = sane(json["origin_server_ts"].as_u64()?) + seconds * 1000;
    Some(crate::clock::here(end))
}

pub(crate) fn is_over<T>(event: &Raw<T>) -> bool {
    expires_at(event).is_some_and(|at| at <= now())
}

/// An edit carries no time of its own. The first version has it. If that isn't here, the time that
/// holds in this chat counts.
pub(crate) async fn edits_what_is_over<T>(room: &Room, event: &Raw<T>) -> bool {
    let json: Value = event.deserialize_as_unchecked().unwrap_or_default();
    let relation = &json["content"]["m.relates_to"];
    let first = relation["event_id"]
        .as_str()
        .filter(|_| relation["rel_type"] == "m.replace")
        .and_then(|id| EventId::parse(id).ok());
    let Some(first) = first else { return false };
    if let Some(first) = on_this_device(room, &first).await {
        return is_over(first.raw());
    }
    let sent = sane(json["origin_server_ts"].as_u64().unwrap_or(0));
    let seconds = crate::rooms::disappearing(room).await;
    seconds.is_some_and(|seconds| sent + seconds * 1000 <= crate::clock::there())
}

/// This device's own copy of a message. Asking the server for one that isn't here would tell it which
/// messages belong together, or what someone was looking for.
pub(crate) async fn on_this_device(room: &Room, event: &EventId) -> Option<TimelineEvent> {
    let client = room.client();
    let cache = client.event_cache()?;
    let (cache, _guard) = cache.room(room.room_id()).await.ok()?;
    cache.find_event(event).await.ok().flatten()
}

/// Delete a message for everyone, with every earlier version of it. The server
/// can't tell which events are edits, so this device has to.
///
/// An error is about the message itself. `false` means that an earlier version
/// of it is still there and that trying again can help.
async fn delete_for_everyone(room: &Room, event: &EventId) -> Result<bool> {
    let client = room.client();
    let cache = client
        .event_cache()
        .ok_or_else(|| internal("There’s no event cache"))?;
    // Without it the others wouldn't believe that the message was deleted.
    let keys = client.encryption().cross_signing_status().await;
    if !keys.is_some_and(|keys| keys.has_self_signing) {
        return Err(Error::new(
            "device_not_approved",
            "Approve this device first.",
        ));
    }
    let (cache, _guard) = cache.room(room.room_id()).await.map_err(internal)?;
    let related = cache
        .find_event_with_relations(event, Some(vec![RelationType::Replacement]))
        .await
        .map_err(internal)?;
    let Some((message, edits)) = related else {
        room.redact(event, None, None).await?;
        return Ok(true);
    };
    // On a second try the message itself may be gone already.
    if !is_deleted(message.raw()) {
        room.redact(event, None, None).await?;
    }
    let mut all = true;
    for edit in edits {
        // Anyone can say that they edited it. The sender can't delete what others wrote. And this
        // device signs that its owner deletes the event, so the server can't be the one who says
        // which: what isn't from inside the encryption doesn't count.
        let encrypted = edit.encryption_info();
        if encrypted.is_none_or(|info| Some(&info.sender) != message.sender().as_ref())
            || edit.sender() != message.sender()
            || is_deleted(edit.raw())
        {
            continue;
        }
        let Some(id) = edit.event_id() else { continue };
        if let Err(error) = room.redact(id, None, None).await.map_err(Error::from)
            && !is_final(&error)
        {
            tracing::info!("An earlier version couldn't be deleted yet: {error}");
            all = false;
        }
    }
    Ok(all)
}

/// Whether the server will give the same answer next time.
fn is_final(error: &Error) -> bool {
    ["forbidden", "not_found"].contains(&error.code)
}

pub(crate) fn is_deleted<T>(event: &Raw<T>) -> bool {
    let content = event.get_field::<Value>("content").ok().flatten();
    content.is_some_and(|content| content.as_object().is_some_and(Map::is_empty))
}

/// Whether this device's own copy of a message was deleted.
pub(crate) async fn is_deleted_here(room: &Room, event: &EventId) -> bool {
    let known = on_this_device(room, event).await;
    known.is_some_and(|known| is_deleted(known.raw()))
}

pub(crate) fn internal(error: impl ToString) -> Error {
    Error::new("internal", error.to_string())
}

impl Engine {
    pub(crate) fn watch_disappearing(&self, active: &Arc<Active>) {
        let weak = Arc::downgrade(active);
        active.client.add_event_handler(
            move |event: OriginalSyncRoomMessageEvent,
                  raw: RawEvent,
                  info: Option<EncryptionInfo>,
                  room: Room| {
                let weak = weak.clone();
                async move {
                    let (Some(active), Some(_)) = (weak.upgrade(), info) else {
                        return;
                    };
                    let raw: Raw<Value> = Raw::from_json(raw.0);
                    active.remember_ending(&room, &event.event_id, &raw).await;
                }
            },
        );

        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            loop {
                let Some(active) = weak.upgrade() else { return };
                let wait = engine.end_what_is_over(&active).await;
                let endings = active.endings.clone();
                drop(active);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => (),
                    _ = endings.changed.notified() => (),
                }
            }
        });
    }

    /// The key of a message can get here after the message, and then nobody is told that a message
    /// arrived. It has its time and its files all the same, also while its chat stays closed.
    pub(crate) fn watch_late_messages(&self, active: &Arc<Active>) {
        let Some(cache) = active.client.event_cache() else {
            return;
        };
        let mut reports = Box::pin(cache.subscribe_to_decryption_reports());
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            while let Some(report) = reports.next().await {
                let Ok(RedecryptorReport::ResolvedUtds { room_id, events }) = report else {
                    continue;
                };
                let Some(active) = weak.upgrade() else { return };
                let Some(room) = active.client.get_room(&room_id) else {
                    continue;
                };
                for id in events {
                    let Some(event) = on_this_device(&room, &id).await else {
                        continue;
                    };
                    active.remember_ending(&room, &id, event.raw()).await;
                    // Older ones come from the history that a new device reads. Their files wait
                    // until someone looks at them.
                    let message = event
                        .raw()
                        .deserialize_as_unchecked::<OriginalSyncRoomMessageEvent>();
                    if let Ok(message) = message
                        && now().saturating_sub(message.origin_server_ts.get().into()) < LATEST
                    {
                        engine.keep_files_of(&active, &message, &room).await;
                    }
                }
            }
        });
    }

    /// Delete what is due. Returns how long to sleep.
    async fn end_what_is_over(&self, active: &Active) -> Duration {
        let mut wait = Duration::from_secs(60 * 60);
        let mut gone = Vec::new();
        for (id, ending) in active.endings().await {
            let due = if ending.own {
                ending.at
            } else {
                ending.at.saturating_add(GRACE)
            };
            if due > now() {
                wait = wait.min(Duration::from_millis(due - now()));
                continue;
            }
            if active.endings.is_at_work(&id) {
                continue;
            }
            if !ending.taken_back {
                crate::ended::remember(&active.client, &id, ending.at).await;
            }
            let Some(room) = active.client.get_room(&ending.room) else {
                active.forget_files_of(&id).await;
                gone.push(id);
                continue;
            };
            if ending.if_begun {
                match room.event(&id, None).await {
                    Ok(event) if is_deleted(event.raw()) => (),
                    Ok(_) => {
                        gone.push(id);
                        continue;
                    }
                    Err(error) => {
                        if is_final(&error.into()) {
                            gone.push(id);
                        } else {
                            wait = wait.min(TRY_AGAIN);
                        }
                        continue;
                    }
                }
            }
            active.forget_files_of(&id).await;
            if !ending.own && !self.may_step_in(&room, &id).await {
                gone.push(id);
                continue;
            }
            match delete_for_everyone(&room, &id).await {
                Ok(true) => gone.push(id),
                Ok(false) => wait = wait.min(TRY_AGAIN),
                Err(error) if is_final(&error) => gone.push(id),
                Err(error) => {
                    tracing::info!("A message couldn't be deleted yet: {error}");
                    wait = wait.min(TRY_AGAIN);
                }
            }
        }
        if !gone.is_empty() {
            active
                .change_endings(|all| gone.iter().for_each(|id| drop(all.remove(id))))
                .await;
        }
        wait
    }

    /// Someone else's message that its own device hasn't deleted.
    async fn may_step_in(&self, room: &Room, id: &EventId) -> bool {
        let Ok(event) = room.load_or_fetch_event(id, None).await else {
            return false;
        };
        let still_there = expires_at(event.raw()).is_some();
        let Ok(Some(me)) = room.get_member_no_sync(room.own_user_id()).await else {
            return false;
        };
        still_there && me.can_redact_other()
    }
}

impl Active {
    pub(crate) async fn remember_ending<T>(&self, room: &Room, id: &EventId, event: &Raw<T>) {
        let Some(at) = expires_at(event) else { return };
        if self.endings().await.contains_key(id) {
            return;
        }
        let json: Value = event.deserialize_as_unchecked().unwrap_or_default();
        let seconds = json["content"][EXPIRES_IN]
            .as_u64()
            .unwrap_or(0)
            .min(LONGEST);
        let ending = Ending {
            room: room.room_id().to_owned(),
            // The server writes the time of sending. It can't put the end off.
            at: at.min(now() + seconds * 1000),
            own: json["sender"] == json!(room.own_user_id()),
            taken_back: false,
            if_begun: false,
        };
        crate::ended::remember(&self.client, id, ending.at).await;
        self.change_endings(|all| drop(all.insert(id.to_owned(), ending)))
            .await;
        self.endings.changed.notify_one();
    }

    /// Delete a message with all its versions because the user says so. That takes several requests,
    /// so it's written down first: if the app ends in between, the next start goes on.
    pub(crate) async fn take_back(&self, room: &Room, id: &EventId) -> Result<()> {
        let mut rest = Ending {
            room: room.room_id().to_owned(),
            at: now(),
            own: true,
            taken_back: true,
            if_begun: false,
        };
        let at_work = AtWork::on(&self.endings, id);
        // If it can't be written down, it's still worth a try.
        let before = self.endings().await.get(id).cloned();
        self.put_ending(id, Some(rest.clone())).await;
        let result = delete_for_everyone(room, id).await;
        match &result {
            Ok(true) => {
                self.forget_files_of(id).await;
                self.put_ending(id, None).await;
            }
            Ok(false) => {
                self.forget_files_of(id).await;
            }
            // An answer that didn't get here says nothing about what the server did.
            Err(error) if error.code == "offline" && before.is_none() => {
                rest.if_begun = true;
                self.put_ending(id, Some(rest)).await;
            }
            Err(_) => self.put_ending(id, before).await,
        }
        drop(at_work);
        self.endings.changed.notify_one();
        result.map(|_| ())
    }

    async fn put_ending(&self, id: &EventId, ending: Option<Ending>) {
        self.change_endings(|all| {
            match ending {
                Some(ending) => drop(all.insert(id.to_owned(), ending)),
                None => drop(all.remove(id)),
            };
        })
        .await;
    }

    /// In a chat that is deleted nothing has to disappear any more.
    pub(crate) async fn forget_endings_in(&self, room: &RoomId) {
        if self
            .endings()
            .await
            .values()
            .any(|ending| ending.room == room)
        {
            self.change_endings(|all| all.retain(|_, ending| ending.room != room))
                .await;
        }
    }

    async fn endings(&self) -> BTreeMap<OwnedEventId, Ending> {
        let mut list = self.endings.list.lock().await;
        if list.is_none() {
            let saved = self
                .client
                .state_store()
                .get_custom_value(STORE_KEY)
                .await
                .ok()
                .flatten();
            *list = Some(
                saved
                    .and_then(|saved| serde_json::from_slice(&saved).ok())
                    .unwrap_or_default(),
            );
        }
        list.clone().unwrap_or_default()
    }

    async fn change_endings(&self, change: impl FnOnce(&mut BTreeMap<OwnedEventId, Ending>)) {
        self.endings().await;
        let mut list = self.endings.list.lock().await;
        let Some(all) = list.as_mut() else { return };
        change(all);
        let saved = serde_json::to_vec(all).unwrap_or_default();
        if let Err(error) = self
            .client
            .state_store()
            .set_custom_value(STORE_KEY, saved)
            .await
        {
            tracing::error!("What disappears couldn't be saved: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_that_no_calendar_knows_becomes_now() {
        assert_eq!(sane(1_000), 1_000);
        let soon = now() + 60_000;
        assert_eq!(sane(soon), soon);
        for at in [9_007_199_254_740_991, u64::MAX] {
            assert!((now() - 1_000..=now()).contains(&sane(at)));
        }
    }

    #[test]
    fn a_message_ends_when_its_time_is_over() {
        let event = |ts: u64| {
            Raw::new(&json!({ "origin_server_ts": ts, "content": { EXPIRES_IN: 30 } })).unwrap()
        };
        assert_eq!(expires_at(&event(1_000)), Some(31_000));
        assert!(is_over(&event(1_000)));
        assert!(!is_over(&event(now())));
        let far = event(9_007_199_254_740_991);
        assert!(expires_at(&far).unwrap() <= now() + 30_000);
        let huge = json!({ "origin_server_ts": 1_000, "content": { EXPIRES_IN: u64::MAX } });
        let huge = Raw::new(&huge).unwrap();
        assert_eq!(expires_at(&huge), Some(1_000 + LONGEST * 1000));
        let plain = Raw::new(&json!({ "origin_server_ts": 1, "content": {} })).unwrap();
        assert!(!is_over(&plain));
    }
}
