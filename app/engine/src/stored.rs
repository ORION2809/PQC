//! What has to happen when a message gets onto this device, or is deleted here.
//!
//! Messages come in many ways: as news, as older history that is read later, or with a key that
//! arrives after them. The same goes for deletions. So this follows what is stored, however it came.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use matrix_sdk::{
    Room, RoomState,
    deserialized_responses::TimelineEvent,
    event_cache::History,
    ruma::{
        EventId, OwnedEventId, OwnedRoomId, RoomId,
        events::room::{message::OriginalSyncRoomMessageEvent, redaction::SyncRoomRedactionEvent},
    },
};
use matrix_sdk_ui::sync_service::State as SyncState;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    Active, Engine,
    disappearing::{
        edits_of, internal, is_deleted, is_deleted_here, is_over, on_this_device, reactions_to,
    },
    rooms,
};

/// Whether everything that was stored before this existed was looked at.
///
/// Once more since reactions go with their message: only what is empty lets its key go.
const LOOKED: &[u8] = b"nacre.stored.looked.2";

/// The same for one chat, until all of them were looked at.
fn looked_at(room: &RoomId) -> Vec<u8> {
    [LOOKED, b"/", room.as_bytes()].concat()
}

/// So long until it's looked at again whether older messages are missing, when some still are and when
/// none are.
const SOON: Duration = Duration::from_secs(60);
const LATER: Duration = Duration::from_secs(60 * 60);
/// The same as long as this device waits for its approval.
const NOT_YET: Duration = Duration::from_secs(10);
/// Between two pieces, so that whatever the person does comes first.
const A_MOMENT: Duration = Duration::from_millis(500);

/// A new device shows the newest messages of each chat. What came before is fetched bit by bit, because
/// the server deletes it after a while, and then no scrolling brings it back. The search finds it then,
/// too.
async fn fetch_history(account: Weak<Active>) {
    // Where the server has no more, although it doesn't say so, and when something came there last.
    let mut complete = BTreeMap::<OwnedRoomId, _>::new();
    for turn in 0_u32.. {
        // Right after signing in, not all of them are here yet.
        let mut rest = turn < 5;
        let Some(rooms) = rooms_of(&account).await else {
            tokio::time::sleep(NOT_YET).await;
            continue;
        };
        for (id, room) in rooms {
            loop {
                let Some(active) = account.upgrade() else {
                    return;
                };
                // Nothing comes in above what somebody is reading, unless it stays open for long.
                let is_open = active.timelines.lock().await.contains_key(id.as_str());
                if room.state() != RoomState::Joined {
                    break;
                }
                let Some(cache) = active.client.event_cache() else {
                    return;
                };
                // Something can have been missed since, for example in a sleep. A chat that is quiet for
                // longer than the server keeps anything has a gap for ever, and isn't asked for again.
                let newest = room.recency_stamp();
                let is_as_before = complete.get(&id) == Some(&newest) && turn % 60 != 59;
                if complete.contains_key(&id)
                    && (is_as_before || !cache.has_gaps(&id).await.unwrap_or(false))
                {
                    break;
                }
                if is_open && turn % 10 != 9 {
                    if cache.has_gaps(&id).await.unwrap_or(true) {
                        rest = true;
                    } else {
                        complete.insert(id.clone(), newest);
                    }
                    break;
                }
                let history = cache.fetch_history(&id).await;
                drop(active);
                match history {
                    Ok(History::Complete) => drop(complete.insert(id.clone(), newest)),
                    Ok(History::HasMore) => {
                        tokio::time::sleep(A_MOMENT).await;
                        continue;
                    }
                    Ok(History::Failed) => rest = true,
                    Err(error) => {
                        tracing::warn!("Older messages stay on the server for now: {error}");
                        rest = true;
                    }
                }
                break;
            }
        }
        if let Some(active) = account.upgrade() {
            let joined = active.client.joined_rooms();
            let is_here = joined
                .iter()
                .all(|room| complete.contains_key(room.room_id()));
            active.has_history.store(is_here, Ordering::Relaxed);
        }
        tokio::time::sleep(if rest { SOON } else { LATER }).await;
    }
}

/// The chats, those with the newest messages first. None as long as this device isn't approved: it couldn't
/// open what it gets.
async fn rooms_of(account: &Weak<Active>) -> Option<Vec<(OwnedRoomId, Room)>> {
    let active = account.upgrade()?;
    let own = active.client.encryption().get_own_device().await;
    if !matches!(own, Ok(Some(own)) if own.is_cross_signed_by_owner()) {
        return None;
    }
    let mut rooms = active.client.joined_rooms();
    rooms.sort_by_key(|room| std::cmp::Reverse(room.recency_stamp()));
    let with_ids = rooms
        .into_iter()
        .map(|room| (room.room_id().to_owned(), room));
    Some(with_ids.collect())
}

impl Engine {
    /// A search that stands on the screen is looked at again. Once for all that comes within some seconds.
    fn tell_the_search(&self, active: &Arc<Active>, told: &Arc<AtomicBool>) {
        if told.swap(true, Ordering::SeqCst) {
            return;
        }
        let (engine, told) = (self.clone(), told.clone());
        active.spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            told.store(false, Ordering::SeqCst);
            engine.emit("search.news", json!({}));
        });
    }

    pub(crate) fn watch_what_is_stored(&self, active: &Arc<Active>) {
        let Some(cache) = active.client.event_cache() else {
            return;
        };
        let cache = cache.clone();
        let mut stored = cache.subscribe_to_stored_events();
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            {
                let Some(active) = weak.upgrade() else { return };
                // The app ended before it was done with these.
                let mut unseen = cache.rooms_with_unseen_events().await;
                let store = active.client.state_store();
                if matches!(store.get_custom_value(LOOKED).await, Ok(None)) {
                    let left = engine.look_at_everything(&active, &unseen).await;
                    if left.is_empty() {
                        let _ = store.set_custom_value(LOOKED, vec![1]).await;
                        for room in active.client.rooms() {
                            let _ = store.remove_custom_value(&looked_at(room.room_id())).await;
                        }
                    }
                    unseen.retain(|id| !left.contains(id));
                } else {
                    let mut read = Vec::new();
                    for id in unseen {
                        let room = active.client.get_room(&id);
                        if let Some(room) = room
                            && !engine.look_at_all_of(&active, &room).await
                        {
                            continue;
                        }
                        read.push(id);
                    }
                    unseen = read;
                }
                // Otherwise the next start looks at them again.
                if active.save_endings().await {
                    for room in unseen.iter().filter(|room| active.is_done_with(room)) {
                        cache.has_seen_stored_events(room).await;
                    }
                }
            }
            if let Some(active) = weak.upgrade() {
                let all = active.client.rooms().into_iter();
                cache
                    .renew_search_of(all.map(|room| room.room_id().to_owned()).collect())
                    .await;
            }
            let told = Arc::new(AtomicBool::new(false));
            loop {
                let got = stored.recv().await;
                let Some(active) = weak.upgrade() else { return };
                engine.tell_the_search(&active, &told);
                match got {
                    Ok((id, events)) => {
                        let mut deleted = Vec::new();
                        if let Some(room) = active.client.get_room(&id) {
                            for event in &events {
                                let message = engine.look_at(&active, &room, event).await;
                                deleted.extend(message.map(|message| (message, event.clone())));
                            }
                            // Without that the next start looks at it again.
                            if !active.save_endings().await || !active.is_done_with(&id) {
                                continue;
                            }
                            if !deleted.is_empty() {
                                let (cache, strong) = (cache.clone(), active);
                                let active = weak.clone();
                                strong.spawn(async move {
                                    forget_once_deleted(active.clone(), room, deleted).await;
                                    if active
                                        .upgrade()
                                        .is_some_and(|active| active.is_done_with(&id))
                                    {
                                        cache.has_seen_stored_events(&id).await;
                                    }
                                });
                                continue;
                            }
                        }
                        cache.has_seen_stored_events(&id).await;
                    }
                    // Too much came at once, and some of it got lost on the way here. It's stored, and
                    // the chats that it belongs to are known.
                    Err(RecvError::Lagged(_)) => {
                        stored = cache.subscribe_to_stored_events();
                        let mut read = Vec::new();
                        for (id, batches) in cache.rooms_not_seen_yet().await {
                            // What couldn't be read is looked at again after the next start.
                            if let Some(room) = active.client.get_room(&id)
                                && !engine.look_at_all_of(&active, &room).await
                            {
                                continue;
                            }
                            read.push((id, batches));
                        }
                        if active.save_endings().await {
                            let read = read.into_iter();
                            for (id, batches) in read.filter(|(id, _)| active.is_done_with(id)) {
                                cache.has_seen_batches(&id, batches).await;
                            }
                        }
                    }
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    /// What came while there was no connection is fetched when it's back. If the app was closed
    /// before that was done, it goes on here.
    pub(crate) fn fill_what_is_missing(&self, active: &Arc<Active>) {
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        let mut state = active.sync.state();
        active.spawn(async move {
            while !matches!(state.get(), SyncState::Running) {
                if state.next().await.is_none() {
                    return;
                }
            }
            // The news of the open chats come first.
            tokio::time::sleep(Duration::from_secs(5)).await;
            let Some(rooms) = weak.upgrade().map(|active| active.client.joined_rooms()) else {
                return;
            };
            for room in rooms {
                let Some(active) = weak.upgrade() else { return };
                let Some(cache) = active.client.event_cache() else {
                    return;
                };
                if let Err(error) = cache.fill_gaps(room.room_id()).await {
                    tracing::warn!("Couldn't look for what is missing: {error}");
                }
            }
            rooms::name_as_signed_everywhere(&engine, weak.clone()).await;
            rooms::time_as_signed_everywhere(weak.clone()).await;
            fetch_history(weak).await;
        });
    }

    /// Do what follows from an event. If it asks for a deletion, returns of which message.
    async fn look_at(
        &self,
        active: &Arc<Active>,
        room: &Room,
        event: &TimelineEvent,
    ) -> Option<OwnedEventId> {
        let raw = event.raw();
        if raw.get_field::<String>("type").ok().flatten().as_deref() == Some("m.room.redaction") {
            let redaction = raw.deserialize_as_unchecked::<SyncRoomRedactionEvent>();
            let rules = room.clone_info().room_version_rules_or_default().redaction;
            return redaction.ok()?.redacts(&rules).map(ToOwned::to_owned);
        }
        if let Some(cache) = active.client.event_cache() {
            cache.look_at_told_deletion(room, event).await;
            cache.look_at_redactions_of(room, event).await;
        }
        active.look_for_key_of(room, event);
        active.look_at_stored(room, event).await;
        self.hear_words(active, room, event).await;
        if event.encryption_info().is_some()
            && !is_over(raw)
            && let Ok(message) = raw.deserialize_as_unchecked::<OriginalSyncRoomMessageEvent>()
            // The server has no files of older messages.
            && crate::clock::surely_now().saturating_sub(message.origin_server_ts.get().into())
                < active.files_last().await
        {
            self.keep_files_of(active, &message, room).await;
        }
        None
    }

    /// What people say about themselves, about how long messages stay and about who is out also counts
    /// when it comes later than the newest message: this device was away, and only then got the rest.
    async fn hear_words(&self, active: &Arc<Active>, room: &Room, event: &TimelineEvent) {
        let info = event.encryption_info().map(|info| &**info);
        if info.is_none() || room.state() != RoomState::Joined {
            return;
        }
        let raw = event.raw();
        let heard = [
            crate::names::read(&active.client, raw, info).await,
            crate::timer::read(room, [(raw, info)]).await,
            crate::let_in::read_who_is_out(room, raw, info).await,
        ];
        let mut is_news = false;
        for one in heard {
            match one {
                Ok(news) => is_news |= news,
                Err(error) => tracing::warn!("A word couldn't be kept: {error}"),
            }
        }
        if is_news {
            self.somebody_has_a_name(active);
        }
    }

    async fn look_at_all_of(&self, active: &Arc<Active>, room: &Room) -> bool {
        let Some(cache) = active.client.event_cache() else {
            return false;
        };
        match cache.stored_events(room.room_id()).await {
            Ok(events) => {
                let mut deleted = Vec::new();
                for event in &events {
                    let Some(message) = self.look_at(active, room, event).await else {
                        continue;
                    };
                    // It counted when it was stored. The app can have been closed before the message went.
                    if is_whole_here(room, &message).await {
                        let again = redact_as_stored(active, room, event).await;
                        if let Err(error) = again {
                            tracing::warn!("A deleted message is still here: {error}");
                            active.is_not_done_with(room);
                        }
                        deleted.push(message);
                    }
                }
                for message in deleted {
                    if is_deleted_here(room, &message).await {
                        active.forget_rest_of(room, &message).await;
                    }
                }
                true
            }
            Err(error) => {
                tracing::warn!("Couldn't look at what is stored: {error}");
                false
            }
        }
    }

    /// What was stored by earlier versions, or while there was too much at once.
    ///
    /// It takes a while with many chats, and the app can be closed meanwhile. The next start goes on with
    /// those that are left, and with those where something came since. Returns what couldn't be done.
    async fn look_at_everything(
        &self,
        active: &Arc<Active>,
        unseen: &[OwnedRoomId],
    ) -> Vec<OwnedRoomId> {
        let store = active.client.state_store();
        let mut left = Vec::new();
        for room in active.client.rooms() {
            let id = room.room_id();
            let key = looked_at(id);
            let is_done = matches!(store.get_custom_value(&key).await, Ok(Some(_)));
            if is_done && !unseen.iter().any(|room| room == id) {
                continue;
            }
            let is_read = self.look_at_all_of(active, &room).await;
            if is_read && active.save_endings().await && active.is_done_with(id) {
                let _ = store.set_custom_value(&key, vec![1]).await;
            } else {
                left.push(id.to_owned());
            }
        }
        left
    }
}

/// Anyone can ask for a deletion, or be named as the one who did. The files and edits go when the
/// message on this device did, which happens a moment later.
///
/// With each of them comes what asked for it. That is stored, so it counted. If the app was closed before the message
/// went, or the disk was full, that is done now.
async fn forget_once_deleted(
    active: Weak<Active>,
    room: Room,
    mut messages: Vec<(OwnedEventId, TimelineEvent)>,
) {
    for wait in [0, 1, 5, 30] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let Some(active) = active.upgrade() else {
            return;
        };
        let mut waiting = Vec::new();
        for (message, asked) in messages {
            if wait > 0
                && is_whole_here(&room, &message).await
                && let Err(error) = redact_as_stored(&active, &room, &asked).await
            {
                tracing::warn!("A deleted message is still here: {error}");
            }
            if is_deleted_here(&room, &message).await {
                active.forget_rest_of(&room, &message).await;
            } else {
                waiting.push((message, asked));
            }
        }
        messages = waiting;
        if messages.is_empty() {
            return;
        }
    }
    let Some(active) = active.upgrade() else {
        return;
    };
    for (message, asked) in messages {
        // On a full disk, for example. Inside the encryption it asks for nothing.
        if asked.encryption_info().is_none() && is_whole_here(&room, &message).await {
            active.is_not_done_with(&room);
        }
    }
}

/// Whether this device has a message, and it isn't deleted.
async fn is_whole_here(room: &Room, message: &EventId) -> bool {
    let here = on_this_device(room, message).await;
    // Of something like a name of the group a little stays.
    here.is_some_and(|here| crate::gone::is_message(&here) && !is_deleted(here.raw()))
}

async fn redact_as_stored(
    active: &Active,
    room: &Room,
    redaction: &TimelineEvent,
) -> crate::Result<()> {
    let cache = active.client.event_cache();
    let cache = cache.ok_or_else(|| internal("There’s no event cache"))?;
    let (cache, _guard) = cache.room(room.room_id()).await.map_err(internal)?;
    cache.redact_as_stored(redaction).await.map_err(internal)
}

impl Active {
    async fn look_at_stored(&self, room: &Room, event: &TimelineEvent) {
        let Some(id) = event.event_id() else { return };
        if is_deleted(event.raw()) {
            if event.encryption_info().is_none() {
                crate::ended::remember_empty(room, id).await;
            }
            return self.forget_rest_of(room, id).await;
        }
        if event.encryption_info().is_none() {
            return;
        }
        self.remember_ending(room, id, event.raw()).await;
        // An edit has no time of its own, and can get here after the message ended.
        let content = event.raw().get_field::<Value>("content").ok().flatten();
        let relation = &content.unwrap_or_default()["m.relates_to"];
        // A reaction, too.
        if relation["rel_type"] == "m.annotation"
            && let Some(first) = relation["event_id"].as_str()
            && let Ok(first) = EventId::parse(first)
            && is_deleted_here(room, &first).await
            && let Err(error) = self.empty_copies(room, &[id.to_owned()]).await
        {
            tracing::warn!("A reaction to a message that is gone is still here: {error}");
            self.is_not_done_with(room);
        }
        if relation["rel_type"] == "m.replace"
            && let Some(first) = relation["event_id"].as_str()
            && let Ok(first) = EventId::parse(first)
            && let Some(first) = on_this_device(room, &first).await
            && (is_deleted(first.raw()) || is_over(first.raw()))
        {
            // Only if the message was here, or its time is over. The server can say of one that this
            // device has never seen that it's gone, and this device would sign the end of its change.
            let own = room.own_user_id();
            let mine = |one: &TimelineEvent| {
                one.sender().as_deref() == Some(own)
                    && one.encryption_info().is_some_and(|info| info.sender == own)
            };
            let own = mine(event) && mine(&first);
            // Over by this device's clock, which can be wrong. It isn't emptied for good at once then.
            if !is_deleted(first.raw()) {
                return self.end_with(room, id, first.raw(), own).await;
            }
            if own {
                self.take_back_late_change(room, id).await;
            }
            if let Err(error) = self.empty_copies(room, &[id.to_owned()]).await {
                tracing::warn!("The edit of a message that is gone is still here: {error}");
                self.is_not_done_with(room);
            }
        }
    }

    /// A message that was deleted takes its files along, and its edits, which hold the newest words.
    /// Whoever deletes it sends that for each of them too, but maybe it never gets here.
    async fn forget_rest_of(&self, room: &Room, message: &EventId) {
        self.forget_files_of(room.room_id(), message).await;
        self.drop_what_waits_for(room, message).await;
        let emptied = async {
            let mut rest = edits_of(room, message).await?;
            rest.extend(reactions_to(room, message).await?);
            if rest.is_empty() {
                return Ok(());
            }
            self.empty_copies(room, &rest).await
        };
        if let Err(error) = emptied.await {
            tracing::warn!("What belongs to a deleted message is still here: {error}");
            self.is_not_done_with(room);
        }
    }

    /// The disk was full, for example. The next start looks at this chat once more.
    fn is_not_done_with(&self, room: &Room) {
        let mut all = self.not_done.lock().expect("not poisoned");
        all.insert(room.room_id().to_owned());
    }

    fn is_done_with(&self, room: &matrix_sdk::ruma::RoomId) -> bool {
        !self.not_done.lock().expect("not poisoned").remove(room)
    }
}
