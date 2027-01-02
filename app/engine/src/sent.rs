//! Changes and reactions, between the device and the server.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use matrix_sdk::{
    Client, QueueWedgeError, Room,
    ruma::{EventId, OwnedEventId, OwnedTransactionId, OwnedUserId, RoomId, TransactionId, UserId},
    send_queue::{LocalEchoContent, RoomSendQueueUpdate},
    store::{QueuedRequest, QueuedRequestKind},
};
use matrix_sdk_ui::timeline::{EditError, Error as TimelineError, Timeline, TimelineEventItemId};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{Active, Engine, rooms};

/// How many of the messages that were just sent are known by both names.
const NAMES: usize = 500;
/// A message gets its new name in the chat a moment after the server has answered.
const MOMENT: Duration = Duration::from_millis(200);
pub(crate) const TRIES: usize = 25;
/// A change that isn't sent, because somebody came since the message was.
pub(crate) const NEWCOMERS: &str = "newcomers";
/// A message that isn't sent, because somebody joined the group since it was written.
pub(crate) const JOINED: &str = "joined_since";
/// A waiting change is older than one from another device of this person. Or its message is gone.
pub(crate) const NEWER: &str = "newer_change";
pub(crate) const GONE: &str = "message_gone";
/// How often to look whether something that was refused may go now.
const LOOK_AGAIN: Duration = Duration::from_secs(60);

/// The names of messages before and after they were sent. Whoever changes a message that is on its
/// way still knows it by the first one when they're done, and it can have the second by then.
#[derive(Default)]
pub(crate) struct Names(
    std::sync::Mutex<VecDeque<(OwnedTransactionId, OwnedEventId)>>,
    /// The last changes that were made here: of which message, and its words before and after.
    std::sync::Mutex<VecDeque<(OwnedEventId, String, String)>>,
);

impl Names {
    /// Until a change has come back from the server, the chat shows it here already, and whoever changes the message
    /// again goes on from it.
    pub(crate) fn saves(&self, event: &EventId, before: Option<String>, words: &str) {
        let mut all = self.1.lock().expect("not poisoned");
        if all.len() == NAMES {
            all.pop_front();
        }
        all.push_back((
            event.to_owned(),
            before.unwrap_or_default(),
            words.to_owned(),
        ));
    }
    /// The message still has the words `now`, and a change made here to those in which somebody `began` is on its way.
    pub(crate) fn is_on_its_way(&self, event: &EventId, now: &str, began: &str) -> bool {
        let all = self.1.lock().expect("not poisoned");
        let mine = all.iter().rev().find(|(one, ..)| one == event);
        // More than one can be on its way: then it has the words of an earlier one, or from before all of them.
        mine.is_some_and(|(_, _, words)| words.trim_end() == began.trim_end())
            && all
                .iter()
                .filter(|(one, ..)| one == event)
                .any(|(_, before, words)| {
                    [before, words]
                        .iter()
                        .any(|one| one.trim_end() == now.trim_end())
                })
    }

    fn add(&self, before: OwnedTransactionId, after: OwnedEventId) {
        let mut all = self.0.lock().expect("not poisoned");
        if all.len() == NAMES {
            all.pop_front();
        }
        all.push_back((before, after));
    }

    pub(crate) fn newest(&self, id: TimelineEventItemId) -> TimelineEventItemId {
        let TimelineEventItemId::TransactionId(before) = &id else {
            return id;
        };
        let all = self.0.lock().expect("not poisoned");
        let sent = all.iter().find(|(one, _)| one == before);
        sent.map_or(id.clone(), |(_, event)| {
            TimelineEventItemId::EventId(event.clone())
        })
    }
}

/// Kept until nothing waits to be sent any more: a change can wait for days, over a lock or a restart,
/// and the user isn't asked twice.
const MAY_HAVE: &[u8] = b"nacre.may_have";
/// By `rooms::place_of`.
pub(crate) type MayHave = HashMap<String, Vec<OwnedUserId>>;
const AGREED: &[u8] = b"nacre.agreed";
/// When somebody pressed “Try again” on a message that waited because somebody had joined.
pub(crate) type Agreed = HashMap<OwnedTransactionId, u64>;

/// To be called when an account is opened.
pub(crate) async fn may_have(client: &Client) -> std::sync::Mutex<MayHave> {
    while_something_waits(client, MAY_HAVE).await
}
/// To be called when an account is opened.
pub(crate) async fn agreed(client: &Client) -> std::sync::Mutex<Agreed> {
    while_something_waits(client, AGREED).await
}

/// What the user said about messages that wait. Once nothing waits, nobody needs it any more.
async fn while_something_waits<T: Default + serde::de::DeserializeOwned>(
    client: &Client,
    key: &[u8],
) -> std::sync::Mutex<T> {
    let store = client.state_store();
    let waiting = store.load_rooms_with_unsent_requests().await;
    if waiting.is_ok_and(|rooms| rooms.is_empty()) {
        let _ = store.remove_custom_value(key).await;
        return Default::default();
    }
    let kept = store.get_custom_value(key).await.ok().flatten();
    let kept = kept.and_then(|kept| serde_json::from_slice(&kept).ok());
    std::sync::Mutex::new(kept.unwrap_or_default())
}

impl Active {
    /// The user said that these people may have this message too, though it's older than they are here.
    pub(crate) async fn they_may_have(
        &self,
        room: &RoomId,
        message: &EventId,
        people: &[OwnedUserId],
    ) {
        let message = crate::rooms::place_of(room, message);
        let all = {
            let mut all = self.may_have.lock().expect("not poisoned");
            let before = match people {
                [] => all.remove(&message),
                people => all.insert(message, people.to_vec()),
            };
            if before.as_deref().unwrap_or_default() == people {
                return;
            }
            serde_json::to_vec(&*all).expect("names and names")
        };
        let store = self.client.state_store();
        if let Err(error) = store.set_custom_value(MAY_HAVE, all).await {
            tracing::warn!("Who may have a message isn't known after the next start: {error}");
        }
    }
    /// The user pressed “Try again”: whoever joined until now may have this message. The app can be locked or closed
    /// before it's out, and then nobody asks a second time.
    pub(crate) async fn agree_to(&self, message: &TransactionId) {
        let all = {
            let mut all = self.agreed.lock().expect("not poisoned");
            all.insert(message.to_owned(), crate::let_in::right_now());
            serde_json::to_vec(&*all).unwrap_or_default()
        };
        if let Err(error) = self
            .client
            .state_store()
            .set_custom_value(AGREED, all)
            .await
        {
            tracing::warn!("That a message may go isn't known after the next start: {error}");
        }
    }
}

/// Was this message refused for that reason the last time?
pub(crate) async fn waits_because_of(room: &Room, message: &TransactionId, why: &str) -> bool {
    let waiting = room.send_queue().subscribe().await;
    waiting.is_ok_and(|(waiting, _)| {
        waiting.iter().any(|one| {
            let LocalEchoContent::Event { send_error, .. } = &one.content else {
                return false;
            };
            one.transaction_id == *message
                && matches!(send_error, Some(QueueWedgeError::GenericApiError { msg }) if msg == why)
        })
    })
}

/// Has the server this message of ours already, and as what?
pub(crate) async fn is_there_already(room: &Room, message: &TransactionId) -> Option<OwnedEventId> {
    let client = room.client();
    let all = client.event_cache()?.stored_events(room.room_id()).await;
    let all = all.ok()?;
    let one = all.iter().find(|one| {
        let of = one.raw().get_field::<Value>("unsigned").ok().flatten();
        of.is_some_and(|of| of["transaction_id"] == *message.as_str())
            && one.sender().as_deref() == Some(room.own_user_id())
    });
    one?.event_id().map(ToOwned::to_owned)
}

/// The server knows for a day what it was asked to send. This is a little less.
pub(crate) const FORGOTTEN: u64 = 20 * 60 * 60 * 1000;

/// The same message of ours, if the server took it since it was written: only its answer got lost, and that is too
/// long ago for the server to say which one it was.
pub(crate) async fn is_there_since(
    room: &Room,
    event: &matrix_sdk::store::SerializableEventContent,
    written: u64,
) -> Option<OwnedEventId> {
    // The clocks can differ by a little.
    let since = written.saturating_sub(10_000);
    let ours = event.raw().0.deserialize_as_unchecked::<Value>().ok()?;
    let ours = ours.as_object()?;
    let client = room.client();
    let all = client
        .event_cache()?
        .stored_events(room.room_id())
        .await
        .ok()?;
    let found = all.iter().find(|one| {
        let content = one.raw().get_field::<Map<String, Value>>("content");
        // What the app adds can be another thing in each try.
        let mut words = ours
            .iter()
            .filter(|(key, _)| !key.starts_with("io.github.orion2809."));
        one.sender().as_deref() == Some(room.own_user_id())
            && one
                .timestamp()
                .is_some_and(|at| u64::from(at.get()) >= since)
            && content.ok().flatten().is_some_and(|there| {
                there.contains_key("msgtype")
                    && words.all(|(key, value)| there.get(key) == Some(value))
            })
    })?;
    found.event_id().map(ToOwned::to_owned)
}

/// Was it only that the message got its other name just then?
pub(crate) fn just_sent(error: &TimelineError) -> bool {
    matches!(
        error,
        TimelineError::EventNotInTimeline(TimelineEventItemId::TransactionId(_))
            | TimelineError::EditError(EditError::InvalidLocalEchoState)
    )
}

pub(crate) async fn moment() {
    tokio::time::sleep(MOMENT).await;
}

/// What the message is called in the chat now.
pub(crate) async fn name_now(
    active: &Active,
    timeline: &Timeline,
    id: TimelineEventItemId,
) -> TimelineEventItemId {
    if matches!(id, TimelineEventItemId::EventId(_)) {
        return id;
    }
    let mut now = id;
    for _ in 0..TRIES {
        now = active.names.newest(now);
        let items = timeline.items().await;
        let mut events = items.iter().filter_map(|item| item.as_event());
        let there = events.any(|item| match &now {
            TimelineEventItemId::EventId(event) => item.event_id() == Some(event),
            id => item.identifier() == *id,
        });
        if there {
            break;
        }
        moment().await;
    }
    now
}

/// A change or a reaction shows on the message that it belongs to, and that one was sent long ago.
pub(crate) fn belongs_to_another(kind: &str, content: &Value) -> bool {
    kind == "m.reaction" || content["m.relates_to"]["rel_type"] == "m.replace"
}

/// A change of this message to these words waits to be sent. The app can have been closed since it was made.
pub(crate) async fn waits_with(room: &Room, message: &EventId, words: &str) -> bool {
    let client = room.client();
    let store = client.state_store();
    let waiting = store.load_send_queue_requests(room.room_id()).await;
    waiting.unwrap_or_default().iter().any(|one| {
        let QueuedRequestKind::Event { content, .. } = &one.kind else {
            return false;
        };
        let (changed, now) = change_in(content);
        changed == message.as_str() && now.as_str().map(str::trim_end) == Some(words.trim_end())
    })
}

/// Which message a change is about, and its new words.
fn change_in(event: &matrix_sdk::store::SerializableEventContent) -> (Value, Value) {
    let content = event.raw().0.deserialize_as_unchecked::<Value>();
    content.map_or((Value::Null, Value::Null), |content| {
        (
            content["m.relates_to"]["event_id"].clone(),
            content["m.new_content"]["body"].clone(),
        )
    })
}

impl Engine {
    pub(crate) fn watch_sent(&self, active: &Arc<Active>) {
        let mut updates = active.client.send_queue().subscribe();
        let mut on_their_way = active.client.send_queue().files_on_their_way();
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            // What is refused at once each time would go round without a pause otherwise.
            let mut tried = None::<std::time::Instant>;
            let mut files = std::collections::BTreeSet::<OwnedTransactionId>::new();
            loop {
                let news = tokio::select! {
                    biased;
                    file = on_their_way.recv() => {
                        // Whoever closes the app is asked about those: nothing sends them until it's open again.
                        if matches!(file, Err(RecvError::Closed)) {
                            return;
                        }
                        if file.is_ok_and(|file| files.insert(file)) {
                            engine.emit("files.going", json!({ "count": files.len() }));
                        }
                        continue;
                    }
                    news = updates.recv() => news,
                };
                match news {
                    Ok(news) => {
                        let Some(active) = weak.upgrade() else { return };
                        let before = files.len();
                        match &news.update {
                            RoomSendQueueUpdate::SentEvent { transaction_id, .. }
                            | RoomSendQueueUpdate::SendError { transaction_id, .. }
                            | RoomSendQueueUpdate::CancelledLocalEvent { transaction_id } => {
                                files.remove(transaction_id);
                            }
                            _ => (),
                        }
                        if files.len() != before {
                            engine.emit("files.going", json!({ "count": files.len() }));
                        }
                        match news.update {
                            RoomSendQueueUpdate::SentEvent {
                                transaction_id,
                                event_id,
                            } => active.names.add(transaction_id, event_id),
                            RoomSendQueueUpdate::SendError { error, .. }
                                if [NEWCOMERS, NEWER, GONE]
                                    .iter()
                                    .any(|why| error.to_string().contains(why)) =>
                            {
                                engine.send_refused(&active, None).await;
                            }
                            // It goes no more by itself. If it's a change, somebody has to say so.
                            RoomSendQueueUpdate::SendError {
                                is_recoverable: false,
                                ..
                            } => {
                                let again = tried.is_none_or(|tried| tried.elapsed() > LOOK_AGAIN);
                                if again {
                                    tried = Some(std::time::Instant::now());
                                }
                                engine.look_at_refused(&active, None, again).await;
                            }
                            _ => (),
                        }
                    }
                    // An end can be among them. Each file that still goes out says so again with its next part.
                    Err(RecvError::Lagged(_)) => {
                        if !std::mem::take(&mut files).is_empty() {
                            engine.emit("files.going", json!({ "count": 0 }));
                        }
                    }
                    Err(RecvError::Closed) => return,
                }
            }
        });
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            loop {
                tokio::time::sleep(LOOK_AGAIN).await;
                let Some(active) = weak.upgrade() else { return };
                engine.send_refused(&active, None).await;
                engine.tell_flips(&active);
                engine.tell_what_was_read(&active).await;
            }
        });
    }

    /// A message that may not be sent says so, with “Try again” beside it. A change or a reaction
    /// that waited for the line, and was refused then, can't say it anywhere: here it looked sent,
    /// and nobody else ever got it. So it goes by itself as soon as it may.
    ///
    /// The person said just now that the changed identity of `accepted` is fine. The chats with them
    /// told that nothing is sent until then, so what waited there for that word goes now, messages
    /// too. What waited because of a stranger in a group goes as soon as there's none.
    pub(crate) async fn send_refused(&self, active: &Active, accepted: Option<&UserId>) {
        self.look_at_refused(active, accepted, true).await;
    }

    /// Without `again` it's only said which changes don't go any more, and the rest waits for the next look.
    async fn look_at_refused(&self, active: &Active, accepted: Option<&UserId>, again: bool) {
        let store = active.client.state_store();
        for id in store
            .load_rooms_with_unsent_requests()
            .await
            .unwrap_or_default()
        {
            let waiting = store.load_send_queue_requests(&id).await;
            let Some(room) = active.client.get_room(&id) else {
                continue;
            };
            let waiting = waiting.unwrap_or_default();
            if !waiting.iter().any(|one| one.is_wedged()) {
                continue;
            }
            // Somebody pressed “Don't send” when the server may have had it already.
            let is_back = |one: &QueuedRequest| {
                one.is_wedged() && matches!(one.kind, QueuedRequestKind::TakeBack { .. })
            };
            if again
                && waiting.iter().any(is_back)
                && let Ok(members) = rooms::members(&room).await
                && self.is_as_it_should_be(&room, members).await.is_ok()
            {
                room.send_queue().take_back_again().await;
            }
            let Ok((echoes, _)) = room.send_queue().subscribe().await else {
                continue;
            };
            // The server had taken it before it was refused here, and only its answer got lost. It would stand here
            // twice after the next start, and “Remove” on the second one would take it away from everybody.
            let mut is_there = Vec::new();
            for echo in &echoes {
                if let LocalEchoContent::Event {
                    send_handle,
                    send_error: Some(_),
                    ..
                } = &echo.content
                    && let message = &echo.transaction_id
                    && active.client.send_queue().tried_at(message).await.is_some()
                    && is_there_already(&room, message).await.is_some()
                {
                    let _ = send_handle.unwedge().await;
                    is_there.push(message.clone());
                }
            }
            let mut not_changed = Vec::new();
            let refused: Vec<_> = echoes
                .into_iter()
                .filter(|echo| !is_there.contains(&echo.transaction_id))
                .filter_map(|echo| match echo.content {
                    LocalEchoContent::Event {
                        serialized_event,
                        send_handle,
                        send_error: Some(QueueWedgeError::GenericApiError { msg }),
                    } if [NEWCOMERS, NEWER, GONE].contains(&msg.as_str()) => {
                        let why = match msg.as_str() {
                            NEWCOMERS => Some("newcomers"),
                            NEWER => Some("elsewhere"),
                            // Whoever deleted it doesn't miss a change of it.
                            _ => None,
                        };
                        let change = why.map(|why| (why, Some(change_in(&serialized_event))));
                        not_changed.push((send_handle, change));
                        None
                    }
                    // The server doesn't take it, and won't the next time. Or the contact has left
                    // the chat for two, and nobody hears of it any more.
                    LocalEchoContent::Event {
                        serialized_event,
                        send_handle,
                        send_error: Some(QueueWedgeError::GenericApiError { msg }),
                    } if msg == "contact_left"
                        || !crate::timeline::REFUSED.contains(&msg.as_str()) =>
                    {
                        let (content, kind) = serialized_event.raw();
                        let content = content.deserialize_as_unchecked::<Value>().ok()?;
                        if belongs_to_another(kind, &content) {
                            let why = if msg == "contact_left" {
                                "left"
                            } else {
                                "refused"
                            };
                            let is_change = kind != "m.reaction";
                            let change = is_change.then(|| change_in(&serialized_event));
                            not_changed.push((send_handle, Some((why, change))));
                        }
                        None
                    }
                    LocalEchoContent::Event {
                        serialized_event,
                        send_handle,
                        send_error: Some(QueueWedgeError::GenericApiError { msg }),
                        // Only what the app itself refused. What the server refused, it refuses again.
                    } if crate::timeline::REFUSED.contains(&msg.as_str()) => {
                        let (content, kind) = serialized_event.raw();
                        let content = content.deserialize_as_unchecked::<Value>().ok()?;
                        // Nobody has to say a word when a stranger has gone, or when it only now
                        // turns out who let them in. No other look at the chat may have seen them.
                        let by_itself = belongs_to_another(kind, &content) || msg == "not_let_in";
                        let waits = accepted.is_some() && msg == "identity_changed";
                        (by_itself || waits).then_some((by_itself, send_handle))
                    }
                    _ => None,
                })
                .collect();
            // The message shows its old words again, and the person can change it once more. Then
            // the app asks about whoever came.
            for (one, told) in not_changed {
                if !one.abort().await.unwrap_or(false) {
                    continue;
                }
                let Some((why, change)) = told else { continue };
                if change.is_none() {
                    self.emit("timeline.not_reacted", json!({ "room": id, "why": why }));
                }
                if let Some((message, text)) = change {
                    // The words with it: they stand nowhere else any more.
                    let news = json!({ "room": id, "why": why, "message": message, "text": text });
                    self.emit("timeline.not_changed", news);
                }
            }
            if !again || refused.is_empty() {
                continue;
            }
            let Ok(members) = rooms::members(&room).await else {
                continue;
            };
            let theirs = accepted.is_some_and(|who| members.iter().any(|one| one.user_id() == who));
            if self.is_as_it_should_be(&room, members).await.is_err() {
                continue;
            }
            let refused = refused
                .into_iter()
                .filter(|(by_itself, _)| *by_itself || theirs);
            for (_, one) in refused {
                if let Err(error) = one.unwedge().await {
                    tracing::warn!("Couldn't send what was refused before: {error}");
                }
            }
        }
    }
}
