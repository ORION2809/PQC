//! Changes and reactions, between the device and the server.

use std::{collections::VecDeque, sync::Arc, time::Duration};

use matrix_sdk::{
    QueueWedgeError,
    ruma::{OwnedEventId, OwnedTransactionId, UserId},
    send_queue::{LocalEchoContent, RoomSendQueueUpdate},
};
use matrix_sdk_ui::timeline::{EditError, Error as TimelineError, Timeline, TimelineEventItemId};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{Active, Engine, rooms};

/// How many of the messages that were just sent are known by both names.
const NAMES: usize = 500;
/// A message gets its new name in the chat a moment after the server has answered.
const MOMENT: Duration = Duration::from_millis(200);
pub(crate) const TRIES: usize = 25;
/// A change that isn't sent, because somebody came since the message was.
pub(crate) const NEWCOMERS: &str = "newcomers";
/// A waiting change is older than one from another device of this person, or its message is gone.
pub(crate) const NEWER: &str = "newer_change";
/// How often to look whether something that was refused may go now.
const LOOK_AGAIN: Duration = Duration::from_secs(60);

/// The names of messages before and after they were sent. Whoever changes a message that is on its
/// way still knows it by the first one when they're done, and it can have the second by then.
#[derive(Default)]
pub(crate) struct Names(std::sync::Mutex<VecDeque<(OwnedTransactionId, OwnedEventId)>>);

impl Names {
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

impl Engine {
    pub(crate) fn watch_sent(&self, active: &Arc<Active>) {
        let mut updates = active.client.send_queue().subscribe();
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            loop {
                match updates.recv().await {
                    Ok(news) => {
                        let Some(active) = weak.upgrade() else { return };
                        match news.update {
                            RoomSendQueueUpdate::SentEvent {
                                transaction_id,
                                event_id,
                            } => active.names.add(transaction_id, event_id),
                            RoomSendQueueUpdate::SendError { error, .. }
                                if [NEWCOMERS, NEWER]
                                    .iter()
                                    .any(|why| error.to_string().contains(why)) =>
                            {
                                engine.send_refused(&active, None).await;
                            }
                            // It goes no more by itself. If it's a change, somebody has to say so.
                            RoomSendQueueUpdate::SendError {
                                is_recoverable: false,
                                ..
                            } => engine.send_refused(&active, None).await,
                            _ => (),
                        }
                    }
                    Err(RecvError::Lagged(_)) => (),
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
            if !waiting.is_ok_and(|all| all.iter().any(|one| one.is_wedged())) {
                continue;
            }
            let Ok((echoes, _)) = room.send_queue().subscribe().await else {
                continue;
            };
            let mut not_changed = Vec::new();
            let refused: Vec<_> = echoes
                .into_iter()
                .filter_map(|echo| match echo.content {
                    LocalEchoContent::Event {
                        send_handle,
                        send_error: Some(QueueWedgeError::GenericApiError { msg }),
                        ..
                    } if msg == NEWCOMERS || msg == NEWER => {
                        not_changed.push((send_handle, (msg == NEWCOMERS).then_some("newcomers")));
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
                            let is_change = kind != "m.reaction";
                            let why = if msg == "contact_left" {
                                "left"
                            } else {
                                "refused"
                            };
                            not_changed.push((send_handle, is_change.then_some(why)));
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
            for (one, why) in not_changed {
                if one.abort().await.unwrap_or(false)
                    && let Some(why) = why
                {
                    self.emit("timeline.not_changed", json!({ "room": id, "why": why }));
                }
            }
            if refused.is_empty() {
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
