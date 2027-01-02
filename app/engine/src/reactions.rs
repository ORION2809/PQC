//! Reactions, given and taken back.
//!
//! The server can't see what a reaction is, so it also takes the same one twice: after two quick
//! taps, or from two devices. Whoever takes theirs back means all of them.

use std::time::Duration;

use matrix_sdk::{
    Room,
    ruma::{EventId, OwnedEventId, events::relation::RelationType},
};
use matrix_sdk_ui::timeline::{Timeline, TimelineEventItemId};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::{
    Active, Error, Result,
    disappearing::{internal, is_deleted, is_old},
};

/// How long the next tap waits until the last one shows.
const SOON: Duration = Duration::from_secs(1);
const TRIES: usize = 5;

async fn is_mine(timeline: &Timeline, id: &TimelineEventItemId, key: &str) -> bool {
    let own = timeline.room().own_user_id();
    timeline.items().await.iter().rev().any(|item| {
        item.as_event().is_some_and(|event| {
            let this = match id {
                TimelineEventItemId::EventId(id) => event.event_id() == Some(&**id),
                TimelineEventItemId::TransactionId(id) => event.transaction_id() == Some(&**id),
            };
            this && event
                .reactions()
                .get(key)
                .is_some_and(|people| people.contains_key(own))
        })
    })
}

/// Wait a moment until a reaction shows, or doesn't show any more.
async fn shows(timeline: &Timeline, id: &TimelineEventItemId, key: &str, there: bool) -> bool {
    let done = async {
        while is_mine(timeline, id, key).await != there {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(SOON, done).await.is_ok()
}

impl Active {
    /// Give a reaction, or take it back.
    pub(crate) async fn react(
        &self,
        timeline: &Timeline,
        id: &TimelineEventItemId,
        key: &str,
    ) -> Result<()> {
        // Two quick taps are one that gives and one that takes back, so the second has to see the
        // first. Taking back shows at once, and may wait for the server without anyone else.
        let what = format!("{id:?} {key}");
        let mut given = self.reacting.lock().await;
        if is_mine(timeline, id, key).await {
            let before = given.get(&what).copied();
            // Given on two devices at once there are two, and one of them can be gone from here before the
            // server's answer to that is.
            let mine = match id {
                TimelineEventItemId::EventId(event) => {
                    all_mine(timeline.room(), event, key).await?
                }
                TimelineEventItemId::TransactionId(_) => Vec::new(),
            };
            let several = mine.len() > 1;
            // From then on it's the next tap that says whether there is one.
            let gone = Mutex::new(false);
            // The server's answer can take long, and the next tap only waits until it shows here.
            let next = async {
                for _ in 0..TRIES {
                    if shows(timeline, id, key, false).await {
                        *gone.lock().await = true;
                        break;
                    }
                }
                drop(given);
            };
            // Between its sending and the answer a reaction can't be taken back for a moment.
            // Nothing happens then.
            let take_back = async {
                if let Err(error) = timeline.toggle_reaction(id, key).await {
                    if !error.to_string().contains("M_NOT_FOUND") {
                        return Err(error.into());
                    }
                    // The server has forgotten it, so the others have to be told.
                    if let TimelineEventItemId::EventId(event) = id {
                        for one in all_mine(timeline.room(), event, key).await? {
                            timeline.room().tell_deletion_if_forgotten(&one).await?;
                        }
                    }
                    return Ok(());
                }
                for _ in 1..TRIES {
                    if *gone.lock().await || shows(timeline, id, key, false).await {
                        break;
                    }
                    // What shows now can be the one that was given meanwhile.
                    let gone = gone.lock().await;
                    if *gone || !is_mine(timeline, id, key).await {
                        break;
                    }
                    timeline.toggle_reaction(id, key).await?;
                }
                Ok::<_, Error>(())
            };
            let work = async {
                tokio::join!(next, take_back).1?;
                if let TimelineEventItemId::EventId(event) = id {
                    let given = self.reacting.lock().await;
                    // Given again meanwhile, and that one stays.
                    if given.get(&what).copied() != before {
                        return Ok(());
                    }
                    let left = all_mine(timeline.room(), event, key).await?;
                    drop(given);
                    take_back_all(timeline.room(), left, several).await?;
                }
                Ok(())
            };
            return Box::pin(self.taking_back(timeline.room(), &mine, work)).await;
        }
        *given.entry(what).or_default() += 1;
        if timeline.toggle_reaction(id, key).await? {
            // On a busy device it can take seconds.
            for _ in 0..TRIES {
                if shows(timeline, id, key, true).await {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// What is left of someone's own reaction to a message after one of them was taken back.
async fn all_mine(room: &Room, event: &EventId, key: &str) -> Result<Vec<OwnedEventId>> {
    let client = room.client();
    let Some(cache) = client.event_cache() else {
        return Ok(Vec::new());
    };
    let (cache, _guard) = cache.room(room.room_id()).await.map_err(internal)?;
    let related = cache
        .find_event_with_relations(event, Some(vec![RelationType::Annotation]))
        .await
        .map_err(internal)?;
    let Some((_, reactions)) = related else {
        return Ok(Vec::new());
    };
    let own = room.own_user_id();
    let mut left: Vec<_> = reactions
        .iter()
        // The server could invent one, with the name of another event of this person.
        .filter(|one| one.encryption_info().is_some_and(|info| info.sender == own))
        .filter(|one| one.sender().as_deref() == Some(own) && !is_deleted(one.raw()))
        .filter(|one| {
            let content = one.raw().get_field::<Value>("content").ok().flatten();
            content.is_some_and(|content| content["m.relates_to"]["key"] == key)
        })
        .filter_map(|one| one.event_id().map(ToOwned::to_owned))
        .collect();
    left.dedup();
    Ok(left)
}

async fn take_back_all(room: &Room, left: Vec<OwnedEventId>, several: bool) -> Result<()> {
    // Usually the only one is the one that is going already.
    if several || left.len() > 1 {
        for id in &left {
            match room.redact(id, None, None).await {
                Err(error) if !error.to_string().contains("M_NOT_FOUND") => {
                    return Err(Error::from(error));
                }
                _ => (),
            }
        }
    }
    for id in &left {
        if is_old(room, id).await {
            room.tell_deletion_if_forgotten(id).await?;
        }
    }
    Ok(())
}
