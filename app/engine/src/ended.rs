//! What a message leaves behind when its time is over.
//!
//! A message that disappeared is deleted on the server like any other, so afterwards it looks like
//! one that somebody took back. This device remembers when each one ended, and nothing else about it.

use matrix_sdk::{
    Client, Room,
    ruma::{EventId, OwnedEventId, RoomId},
};
use serde_json::{Value, json};

use crate::rooms;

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
            && let Some(end) = end_of(&room.client(), &event).await
        {
            item["reply"]["expires_at"] = json!(end);
        }
        if item["kind"] != "deleted" {
            continue;
        }
        let event = item["event"].as_str();
        let Some(event) = event.and_then(|id| OwnedEventId::try_from(id).ok()) else {
            continue;
        };
        let mut end = end_of(&room.client(), &event).await;
        if end.is_none() {
            // This device never saw the message.
            if lasts.is_none() {
                lasts = Some(rooms::disappearing(room).await);
            }
            end = guess(item, lasts.flatten());
        }
        if let Some(end) = end {
            item["expires_at"] = json!(end);
        }
    }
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
