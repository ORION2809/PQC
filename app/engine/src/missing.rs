//! Messages that the server leaves out.
//!
//! It can't read what it passes on, but it could keep a message to itself, and nobody would notice. So
//! each message says inside the encryption which one its device sent before. If that one isn't here,
//! though everything around it is, the chat says that something is missing.
//!
//! There are honest reasons for a message not to be here. In each of those nothing is said: rather a
//! message that is missing without a word than a word about one that isn't missing.

use std::collections::{BTreeMap, BTreeSet};

use matrix_sdk::{
    Client, Room,
    deserialized_responses::TimelineEvent,
    ruma::{OwnedDeviceId, OwnedUserId, events::ignored_user_list::IgnoredUserListEventContent},
};
use matrix_sdk_base::crypto::olm::{AFTER, PLACE};
use serde::Serialize;

use crate::{
    Result,
    clock::there,
    disappearing::{internal, is_deleted},
};

/// About as many of the newest messages are looked at.
const NEWEST: usize = 500;
/// The server deletes messages after some time, and this device could have been away until then.
const LONGEST: u64 = 25 * 24 * 60 * 60 * 1000;

/// Until when somebody was blocked, in milliseconds since 1970. What they wrote until then isn't here.
type Blocked = BTreeMap<OwnedUserId, u64>;
const BLOCKED: &[u8] = b"nacre.missing.blocked";

async fn blocked(client: &Client) -> Result<Blocked> {
    let saved = client.state_store().get_custom_value(BLOCKED).await?;
    Ok(match saved {
        Some(saved) => serde_json::from_slice(&saved)?,
        None => Blocked::new(),
    })
}

/// To be called at the start, and when the list of blocked people changes.
pub(crate) async fn note_blocked(client: &Client) -> Result<()> {
    let list = client
        .account()
        .account_data::<IgnoredUserListEventContent>()
        .await?;
    let list = list.map(|list| list.deserialize()).transpose()?;
    let list = list.map(|list| list.ignored_users).unwrap_or_default();
    let before = blocked(client).await?;
    let mut now = before.clone();
    for (user, until) in &mut now {
        if *until == u64::MAX && !list.contains_key(user) {
            *until = there();
        }
    }
    now.extend(list.into_keys().map(|user| (user, u64::MAX)));
    if now != before {
        let now = serde_json::to_vec(&now)?;
        client.state_store().set_custom_value(BLOCKED, now).await?;
    }
    Ok(())
}

/// What counts of an event.
struct One {
    /// The device that sent it.
    from: Option<(OwnedUserId, Option<OwnedDeviceId>)>,
    sender: Option<OwnedUserId>,
    place: Option<String>,
    after: Option<String>,
    /// Nobody can say which message it was: it was deleted, or it can't be opened.
    is_blank: bool,
    at: u64,
}

impl One {
    fn new(event: &TimelineEvent) -> Self {
        let field = |name| event.raw().get_field::<String>(name).ok().flatten();
        let info = event.encryption_info();
        // Inside the encryption, or the server could write it.
        let after = info.and_then(|_| field(AFTER));
        let place = info.and_then(|_| field(PLACE));
        Self {
            from: info.map(|info| (info.sender.clone(), info.sender_device.clone())),
            sender: event.sender(),
            is_blank: event.kind.is_utd() || is_deleted(event.raw()) && place.is_none(),
            place,
            after,
            at: event.timestamp().map_or(0, |at| at.get().into()),
        }
    }
}

/// Which of these messages, given by their position, come after one that isn't among them. Whether it
/// was here earlier is still to be asked.
fn suspicious(all: &[One], blocked: &Blocked, now: u64) -> Vec<usize> {
    let here: BTreeSet<&str> = all.iter().filter_map(|one| one.place.as_deref()).collect();
    let mut found = Vec::new();
    for (at, one) in all.iter().enumerate() {
        let (Some(after), Some(from)) = (&one.after, &one.from) else {
            continue;
        };
        if here.contains(after.as_str()) {
            continue;
        }
        // Something older from the same device has to be here, or this device came later than that.
        let earlier = all[..at]
            .iter()
            .rposition(|other| other.from.as_ref() == Some(from) && is_before(other, after));
        let Some(earlier) = earlier else { continue };
        let blank = all[earlier..at]
            .iter()
            .any(|other| other.is_blank && other.sender == one.sender);
        // What a blocked person writes isn't passed on, because this user wants it so.
        let was_blocked = blocked
            .get(&from.0)
            .is_some_and(|until| *until > all[earlier].at);
        if !blank && !was_blocked && now.saturating_sub(all[earlier].at) < LONGEST {
            found.push(at);
        }
    }
    found
}

/// Whether a message was sent before the one of this name, by the same device.
fn is_before(one: &One, name: &str) -> bool {
    let split = |name: &str| {
        let (session, index) = name.rsplit_once(':')?;
        Some((session.to_owned(), index.parse::<u32>().ok()?))
    };
    let (Some(place), Some(name)) = (one.place.as_deref().and_then(split), split(name)) else {
        return false;
    };
    // A device uses one session after the other.
    place.0 != name.0 || place.1 < name.1
}

/// From whom something is missing in a chat, and when the message after it was sent. That one can be
/// a reaction, which stands somewhere else.
#[derive(Debug, Serialize)]
pub(crate) struct Missing {
    from: OwnedUserId,
    at: u64,
}

pub(crate) async fn in_chat(room: &Room) -> Result<Vec<Missing>> {
    let client = room.client();
    let Some(cache) = client.event_cache() else {
        return Ok(Vec::new());
    };
    let events = cache.newest_events(room.room_id(), NEWEST).await;
    let events = events.map_err(internal)?;
    let all: Vec<One> = events.iter().map(One::new).collect();
    let mut missing = Vec::new();
    for at in suspicious(&all, &blocked(&client).await?, there()) {
        let (Some(sender), Some(after)) = (&all[at].sender, &all[at].after) else {
            continue;
        };
        // It can have been here and be gone since, like one that disappeared. And without its key nobody
        // knows whether it was meant for this device.
        let encryption = client.encryption();
        if encryption.was_opened(room.room_id(), sender, after).await? == Some(false) {
            missing.push(Missing {
                from: sender.clone(),
                at: all[at].at,
            });
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{device_id, user_id};

    use super::{Blocked, LONGEST, One};

    fn one(place: &str, after: &str) -> One {
        let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        let user = user_id!("@ann:x").to_owned();
        One {
            from: Some((user.clone(), Some(device_id!("PHONE").to_owned()))),
            sender: Some(user),
            place: some(place),
            after: some(after),
            is_blank: false,
            at: 1000,
        }
    }

    fn suspicious(all: &[One], now: u64) -> Vec<usize> {
        super::suspicious(all, &Blocked::new(), now)
    }

    fn blank() -> One {
        One {
            from: None,
            is_blank: true,
            ..one("", "")
        }
    }

    #[test]
    fn only_what_nothing_else_explains_is_missing() {
        let none: [usize; 0] = [];
        let now = 5000;
        let all = || {
            vec![
                one("a:0", ""),
                one("a:1", "a:0"),
                one("a:3", "a:2"),
                one("b:0", "a:3"),
                one("b:1", "b:0"),
            ]
        };
        assert_eq!(suspicious(&all(), now), [2]);
        // Indices alone say nothing: a device can use one up without sending anything.
        let mut complete = all();
        complete[2] = one("a:3", "a:1");
        assert_eq!(suspicious(&complete, now), none);

        // The last of a session, and the first of the next.
        let mut last = all();
        last[2] = one("a:3", "a:1");
        last.remove(3);
        assert_eq!(suspicious(&last, now), [3]);

        // Nothing older is here: this device came later.
        assert_eq!(suspicious(&all()[2..], now), none);
        // Something was deleted there, or can't be opened.
        let mut deleted = all();
        deleted.insert(2, blank());
        assert_eq!(suspicious(&deleted, now), none);
        // The server may have deleted it.
        assert_eq!(suspicious(&all(), LONGEST + 2000), none);
        // They were blocked meanwhile.
        for (until, found) in [(2000, vec![]), (500, vec![2])] {
            let blocked = Blocked::from([(user_id!("@ann:x").to_owned(), until)]);
            assert_eq!(super::suspicious(&all(), &blocked, now), found);
        }
        // From another device.
        let mut other = all();
        other[2].from.as_mut().unwrap().1 = Some(device_id!("LAPTOP").to_owned());
        assert_eq!(suspicious(&other, now), none);
    }
}
