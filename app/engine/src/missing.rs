//! Messages that the server leaves out.
//!
//! It can't read what it passes on, but it could keep a message to itself, and nobody would notice. So
//! each message says inside the encryption which one its device sent before. If that one isn't here,
//! though everything around it is, the chat says that something is missing.
//!
//! There are honest reasons for a message not to be here. In each of those nothing is said: rather a
//! message that is missing without a word than a word about one that isn't missing.
//!
//! It could also pass one on hours later. “Yes” would then answer another question. So each message
//! says when it was written, too, and the chat shows that if the server gives another time.

use std::collections::{BTreeMap, BTreeSet};

use matrix_sdk::{
    Client, Room,
    deserialized_responses::TimelineEvent,
    ruma::{
        OwnedDeviceId, OwnedEventId, OwnedUserId,
        events::ignored_user_list::IgnoredUserListEventContent,
    },
};
use matrix_sdk_base::crypto::olm::{AFTER, PLACE, WRITTEN};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    Result,
    absence::Absence,
    clock::there,
    disappearing::{internal, is_deleted},
};

/// About as many of the newest messages are looked at.
const NEWEST: usize = 500;
/// The server deletes messages after some time, and this device could have been away until then.
const LONGEST: u64 = 25 * 24 * 60 * 60 * 1000;

/// A message takes seconds, and clocks differ a little.
const LATE: u64 = 10 * 60 * 1000;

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
    event: Option<OwnedEventId>,
    /// When its device sent it, by the server's clock.
    written: Option<u64>,
}

impl One {
    fn new(event: &TimelineEvent) -> Self {
        fn read<T: DeserializeOwned>(event: &TimelineEvent, name: &str) -> Option<T> {
            event.raw().get_field(name).ok().flatten()
        }
        let field = |name| read::<String>(event, name);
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
            event: event.event_id().map(ToOwned::to_owned),
            written: info.and_then(|_| read(event, WRITTEN)),
        }
    }

    fn is_late(&self) -> Option<Late> {
        let written = self.written?;
        (written.abs_diff(self.at) > LATE).then_some(Late {
            event: self.event.clone()?,
            written,
        })
    }
}

/// Which of these messages, given by their position, come after one that isn't among them. Whether it
/// was here earlier is still to be asked.
fn suspicious(all: &[One], blocked: &Blocked, away: &[Absence], now: u64) -> Vec<usize> {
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
        // The chat says already that this device was away for so long that the server kept nothing.
        let was_away = away
            .iter()
            .any(|away| away.from < one.at && away.to > all[earlier].at);
        if !blank && !was_blocked && !was_away && now.saturating_sub(all[earlier].at) < LONGEST {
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

/// A message that was written at another time than the server says.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Late {
    event: OwnedEventId,
    written: u64,
}

#[derive(Debug, Serialize)]
pub(crate) struct Withheld {
    missing: Vec<Missing>,
    late: Vec<Late>,
}

/// The newest events that this device has of a chat.
pub(crate) async fn newest(room: &Room) -> Result<Vec<TimelineEvent>> {
    let client = room.client();
    let Some(cache) = client.event_cache() else {
        return Ok(Vec::new());
    };
    let events = cache.newest_events(room.room_id(), NEWEST).await;
    events.map_err(internal)
}

pub(crate) async fn in_chat(
    room: &Room,
    events: &[TimelineEvent],
    away: &[Absence],
) -> Result<Withheld> {
    let client = room.client();
    let all: Vec<One> = events.iter().map(One::new).collect();
    let mut missing = Vec::new();
    for at in suspicious(&all, &blocked(&client).await?, away, there()) {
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
    let late = all.iter().filter_map(One::is_late).collect();
    Ok(Withheld { missing, late })
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{device_id, event_id, user_id};

    use super::{Absence, Blocked, LONGEST, One};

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
            event: Some(event_id!("$one").to_owned()),
            written: None,
        }
    }

    fn suspicious(all: &[One], now: u64) -> Vec<usize> {
        super::suspicious(all, &Blocked::new(), &[], now)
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
            assert_eq!(super::suspicious(&all(), &blocked, &[], now), found);
        }
        // This device was away for longer than the server keeps messages.
        for (to, found) in [(2000, vec![]), (500, vec![2])] {
            let away = [Absence {
                from: 100,
                to,
                days: 7,
            }];
            let blocked = Blocked::new();
            assert_eq!(super::suspicious(&all(), &blocked, &away, now), found);
        }
        // From another device.
        let mut other = all();
        other[2].from.as_mut().unwrap().1 = Some(device_id!("LAPTOP").to_owned());
        assert_eq!(suspicious(&other, now), none);
    }

    #[test]
    fn a_message_that_was_held_back_for_long_is_late() {
        let at = 100_000_000;
        let one = |written: Option<u64>| One {
            at,
            written,
            ..one("a:0", "")
        };
        for (written, late) in [
            (None, false),
            (Some(at - 60_000), false),
            (Some(at + 60_000), false),
            (Some(at - 3_600_000), true),
            // The server says that it's older than it is.
            (Some(at + 3_600_000), true),
        ] {
            assert_eq!(one(written).is_late().is_some(), late, "{written:?}");
        }
    }
}
