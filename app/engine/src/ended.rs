//! What a message leaves behind when its time is over.
//!
//! A message that disappeared is deleted on the server like any other, so afterwards it looks like
//! one that somebody took back. This device remembers when each one ended, and nothing else about it.

use matrix_sdk::{
    Client, Room,
    ruma::{EventId, OwnedEventId, RoomId},
};
use serde_json::{Value, json};

use crate::{disappearing::on_this_device, rooms};

const PREFIX: &str = "nacre.ended/";
const NEWEST: &str = "nacre.newest_ending/";

fn key(room: &Room, event: &EventId) -> Vec<u8> {
    format!("{PREFIX}{}", rooms::place_of(room.room_id(), event)).into_bytes()
}

/// How earlier versions wrote it down: for every chat that has an event with this ID.
fn earlier_key(event: &EventId) -> Vec<u8> {
    format!("{PREFIX}{event}").into_bytes()
}

pub(crate) async fn remember(room: &Room, event: &EventId, at: u64) {
    let saved = room
        .client()
        .state_store()
        .set_custom_value(&key(room, event), at.to_string().into_bytes())
        .await;
    if let Err(error) = saved {
        tracing::warn!("When a message ends couldn't be saved: {error}");
    }
}

pub(crate) async fn forget(room: &Room, event: &EventId) {
    for key in [key(room, event), earlier_key(event)] {
        let _ = room.client().state_store().remove_custom_value(&key).await;
    }
}

fn newest_of(room: &RoomId) -> Vec<u8> {
    format!("{NEWEST}{room}").into_bytes()
}

/// When the newest messages of a chat that have an end were written, and when they end. Once they have
/// ended nothing else says when somebody last wrote there. It's more than one, because the newest can be taken back.
pub(crate) async fn remember_newest(
    client: &Client,
    room: &RoomId,
    (id, sent, end): (&EventId, u64, u64),
) {
    const KEPT: usize = 5;
    // They come in from several places at once.
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE_AT_A_TIME.lock().await;
    let mut all = newest_in(client, room).await;
    let is_known = all.iter().any(|(known, ..)| known.as_deref() == Some(id));
    if is_known || all.len() >= KEPT && all.iter().all(|(_, at, _)| *at >= sent) {
        return;
    }
    all.push((Some(id.to_owned()), sent, end));
    all.sort_by_key(|(_, at, _)| std::cmp::Reverse(*at));
    all.truncate(KEPT);
    let line = |(id, sent, end): (Option<OwnedEventId>, u64, u64)| {
        let id = id.map(|id| format!(" {id}")).unwrap_or_default();
        format!("{sent} {end}{id}")
    };
    let value = all.into_iter().map(line).collect::<Vec<_>>().join("\n");
    let value = value.into_bytes();
    let store = client.state_store();
    if let Err(error) = store.set_custom_value(&newest_of(room), value).await {
        tracing::warn!("When someone last wrote couldn't be saved: {error}");
    }
}

/// The newest first. What an earlier version wrote names no message.
async fn newest_in(client: &Client, room: &RoomId) -> Vec<(Option<OwnedEventId>, u64, u64)> {
    let saved = client
        .state_store()
        .get_custom_value(&newest_of(room))
        .await;
    let saved = saved.ok().flatten().unwrap_or_default();
    let read = |line: &str| {
        let mut parts = line.split(' ');
        let (sent, end) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        Some((parts.next().and_then(|id| id.try_into().ok()), sent, end))
    };
    String::from_utf8_lossy(&saved)
        .lines()
        .filter_map(read)
        .collect()
}

/// To the second no device knows the other's time, and a device whose clock is a little ahead has the server delete
/// its messages a little early.
const NEARLY: u64 = 10_000;

/// When the newest message was written that disappeared from a chat by itself. One that somebody took
/// back before its end never did.
pub(crate) async fn last_that_ended(room: &Room) -> Option<u64> {
    let now = crate::disappearing::now();
    for (id, sent, end) in newest_in(&room.client(), room.room_id()).await {
        if end > now {
            continue;
        }
        let times = match &id {
            Some(id) => times_of(room, id).await,
            None => None,
        };
        let deleted_at = times.and_then(|times| times["deleted_at"].as_u64());
        let was_taken_back = deleted_at.is_some_and(|at| crate::clock::here(at) + NEARLY < end);
        if !was_taken_back {
            return Some(sent);
        }
    }
    None
}

pub(crate) async fn forget_newest(client: &Client, room: &RoomId) {
    let _ = client
        .state_store()
        .remove_custom_value(&newest_of(room))
        .await;
}

/// When this message ended or will end, in milliseconds since 1970.
pub(crate) async fn end_of(room: &Room, event: &EventId) -> Option<u64> {
    for key in [key(room, event), earlier_key(event)] {
        let saved = room.client().state_store().get_custom_value(&key).await;
        if let Some(saved) = saved.ok().flatten() {
            return std::str::from_utf8(&saved).ok()?.parse().ok();
        }
    }
    None
}

/// Gives deleted messages that had an end the same `expires_at` as before, so that the interface
/// stops showing them then.
pub(crate) async fn mark(room: &Room, items: impl Iterator<Item = &mut Value>) {
    // Asked for only when it's needed, and once.
    let mut lasts = None;
    for item in items {
        // What it answers can have ended before it. That one was emptied, and doesn't say why any more.
        if item["reply"]["content"]["kind"] == "deleted"
            && let Some(event) = item["reply"]["event"].as_str()
            && let Ok(event) = OwnedEventId::try_from(event)
        {
            let mut end = end_of(room, &event).await;
            if end.is_none()
                && !was_open(room, &event).await
                && let Some(times) = times_of(room, &event).await
            {
                end = guess(&times, how_long(room, &times, &mut lasts).await);
            }
            if let Some(end) = end {
                item["reply"]["expires_at"] = json!(end);
            } else if !is_proven(room, &event).await {
                item["reply"]["content"]["unproven"] = json!(true);
            }
        }
        if item["kind"] != "deleted" {
            continue;
        }
        let event = item["event"].as_str();
        let Some(event) = event.and_then(|id| OwnedEventId::try_from(id).ok()) else {
            continue;
        };
        let mut end = end_of(room, &event).await;
        // One that this device had open would have left its end here. Somebody took that one back.
        if end.is_none() && !was_open(room, &event).await {
            let lasts = how_long(room, item, &mut lasts).await;
            end = guess(item, lasts);
            // Somebody took it back before its time. The line about that goes when the message would have,
            // as on the devices that had it open.
            if end.is_none()
                && let Some(end) = end_by(item, lasts)
            {
                item["expires_at"] = json!(end);
            }
        }
        if let Some(end) = end {
            item["expires_at"] = json!(end);
        } else if !is_proven(room, &event).await {
            item["unproven"] = json!(true);
        }
    }
}

/// How long messages stayed when this one was written, or else how long they stay now.
async fn how_long(room: &Room, item: &Value, lasts: &mut Option<Option<u64>>) -> Option<u64> {
    if let Some(written) = item["at"].as_u64()
        && let Some(held) = crate::timer::held_at(room, written).await
    {
        return (held > 0).then_some(held);
    }
    if lasts.is_none() {
        *lasts = Some(rooms::disappearing(room).await);
    }
    lasts.flatten()
}

/// When a message that an answer quotes was written and deleted.
async fn times_of(room: &Room, id: &EventId) -> Option<Value> {
    let event = on_this_device(room, id).await?;
    let unsigned = event.raw().get_field::<Value>("unsigned").ok()??;
    let because = &unsigned["redacted_because"];
    let deleted_at = because["origin_server_ts"].as_u64()?;
    // This device emptied its own copy, by its own clock. Everything else has the server's time.
    let deleted_at = match because["event_id"] == json!("$emptied") {
        true => crate::clock::at_the_server(deleted_at),
        false => deleted_at,
    };
    let at = event.raw().get_field::<u64>("origin_server_ts").ok()??;
    Some(json!({ "at": at, "deleted_at": deleted_at }))
}

/// Whether this device could read the message before it was deleted.
async fn was_open(room: &Room, id: &EventId) -> bool {
    let event = on_this_device(room, id).await;
    event.is_some_and(|event| event.encryption_info().is_some())
}

/// Whether more than the server says that a message was deleted. The app only takes the words off one
/// that it had if that's right. Of one that came without them, only the signature of whoever wrote it
/// says so.
pub(crate) async fn is_proven(room: &Room, id: &EventId) -> bool {
    let Some(event) = on_this_device(room, id).await else {
        return false;
    };
    if event.encryption_info().is_some() {
        return true;
    }
    let unsigned = event.raw().get_field::<Value>("unsigned").ok().flatten();
    let because = unsigned.map(|unsigned| unsigned["redacted_because"].clone());
    let because = because.unwrap_or_default();
    let (Some(reason), Some(sender)) = (because["content"]["reason"].as_str(), event.sender())
    else {
        return false;
    };
    let encryption = room.client().encryption();
    because["sender"] == *sender.as_str()
        && encryption
            .is_deletion_signed(room.room_id(), &sender, id, reason)
            .await
}

/// Deleted after just the time that messages last in this chat, or later: then it ended by itself.
fn guess(item: &Value, lasts: Option<u64>) -> Option<u64> {
    let end = end_by(item, lasts)?;
    (item["deleted_at"].as_u64()? + NEARLY >= end).then_some(end)
}

fn end_by(item: &Value, lasts: Option<u64>) -> Option<u64> {
    item["at"].as_u64()?.checked_add(lasts?.checked_mul(1000)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_taken_back_early_is_not_one_that_ended() {
        let deleted = |at: u64| json!({ "kind": "deleted", "at": 1_000, "deleted_at": at });
        assert_eq!(guess(&deleted(31_500), Some(30)), Some(31_000));
        assert_eq!(guess(&deleted(20_000), Some(30)), None);
        assert_eq!(guess(&deleted(27_000), Some(30)), Some(31_000));
        assert_eq!(guess(&deleted(99_000), None), None);
        assert_eq!(guess(&json!({ "at": 1_000 }), Some(30)), None);
    }
}
