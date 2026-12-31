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

fn key(event: &EventId) -> Vec<u8> {
    format!("{PREFIX}{event}").into_bytes()
}

pub(crate) async fn remember(client: &Client, event: &EventId, at: u64) {
    let saved = client
        .state_store()
        .set_custom_value(&key(event), at.to_string().into_bytes())
        .await;
    if let Err(error) = saved {
        tracing::warn!("When a message ends couldn't be saved: {error}");
    }
}

pub(crate) async fn forget(client: &Client, event: &EventId) {
    let _ = client.state_store().remove_custom_value(&key(event)).await;
}

fn newest_of(room: &RoomId) -> Vec<u8> {
    format!("{NEWEST}{room}").into_bytes()
}

/// When the newest message of a chat that has an end was written, and when it ends. Once everything
/// in a chat has ended nothing else says when somebody last wrote there.
pub(crate) async fn remember_newest(client: &Client, room: &RoomId, sent: u64, end: u64) {
    if newest_in(client, room)
        .await
        .is_some_and(|(at, _)| at >= sent)
    {
        return;
    }
    let value = format!("{sent} {end}").into_bytes();
    let store = client.state_store();
    if let Err(error) = store.set_custom_value(&newest_of(room), value).await {
        tracing::warn!("When someone last wrote couldn't be saved: {error}");
    }
}

pub(crate) async fn newest_in(client: &Client, room: &RoomId) -> Option<(u64, u64)> {
    let saved = client
        .state_store()
        .get_custom_value(&newest_of(room))
        .await;
    let saved = String::from_utf8(saved.ok().flatten()?).ok()?;
    let (sent, end) = saved.split_once(' ')?;
    Some((sent.parse().ok()?, end.parse().ok()?))
}

pub(crate) async fn forget_newest(client: &Client, room: &RoomId) {
    let _ = client
        .state_store()
        .remove_custom_value(&newest_of(room))
        .await;
}

/// When this message ended or will end, in milliseconds since 1970.
pub(crate) async fn end_of(client: &Client, event: &EventId) -> Option<u64> {
    let saved = client.state_store().get_custom_value(&key(event)).await;
    let saved = saved.ok().flatten()?;
    std::str::from_utf8(&saved).ok()?.parse().ok()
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
            let mut end = end_of(&room.client(), &event).await;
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
        let mut end = end_of(&room.client(), &event).await;
        // One that this device had open would have left its end here. Somebody took that one back.
        if end.is_none() && !was_open(room, &event).await {
            end = guess(item, how_long(room, item, &mut lasts).await);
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
    let deleted_at = unsigned["redacted_because"]["origin_server_ts"].as_u64()?;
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
    let end = item["at"]
        .as_u64()?
        .checked_add(lasts?.checked_mul(1000)?)?;
    (item["deleted_at"].as_u64()? >= end).then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_taken_back_early_is_not_one_that_ended() {
        let deleted = |at: u64| json!({ "kind": "deleted", "at": 1_000, "deleted_at": at });
        assert_eq!(guess(&deleted(31_500), Some(30)), Some(31_000));
        assert_eq!(guess(&deleted(20_000), Some(30)), None);
        assert_eq!(guess(&deleted(99_000), None), None);
        assert_eq!(guess(&json!({ "at": 1_000 }), Some(30)), None);
    }
}
