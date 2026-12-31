//! What people call themselves.
//!
//! Names stand in the list of members, and the server can write any name there. If it gave two people
//! in a group each other's names, everything that one of them says would seem to come from the other.
//! So each message says inside the encryption what its sender is called, and from then on that counts.
//! Until someone has written something, their name is what the server says, as for everyone whom this
//! person has never heard from.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, RwLock},
};

use matrix_sdk::{
    Client, Room,
    deserialized_responses::{EncryptionInfo, VerificationLevel, VerificationState},
    ruma::{OwnedUserId, UserId, events::AnySyncTimelineEvent, serde::Raw},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Active, Engine, Result, clock::there};

const NAME: &str = "io.github.orion2809.name";
/// An event with nothing else in it, for when somebody gave themselves a new name.
const NEW_NAME: &str = "io.github.orion2809.new_name";
const KEY: &[u8] = b"nacre.names";
/// More than this isn't believed, in milliseconds. A name from the future could never be changed.
const CLOCKS_DIFFER: u64 = 10 * 60 * 1000;
/// Nobody reads more of a name.
const LONGEST: usize = 100;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Said {
    name: String,
    /// Since when, in milliseconds since 1970. Older messages can come later, and another device of
    /// the same person may not know of it yet.
    at: u64,
}

impl Said {
    fn say(&self, client: &Client) {
        client.say_with_every_message(NAME, json!(self));
    }
}

type Names = BTreeMap<OwnedUserId, Said>;

/// The names that each account on this device has heard.
static HEARD: LazyLock<RwLock<HashMap<OwnedUserId, Names>>> = LazyLock::new(Default::default);

/// Whether that is news.
fn hear(names: &mut Names, user: &UserId, name: &str, at: u64, now: u64) -> bool {
    let name: String = name.trim().chars().take(LONGEST).collect();
    if name.is_empty() || at > now.saturating_add(CLOCKS_DIFFER) {
        return false;
    }
    let before = names.get(user);
    if before.is_some_and(|before| before.at >= at) {
        return false;
    }
    let is_news = before.is_none_or(|before| before.name != name);
    names.insert(user.to_owned(), Said { name, at });
    is_news
}

/// To be called when an account is opened.
pub(crate) async fn start(client: &Client) -> Result<()> {
    let Some(own) = client.user_id() else {
        return Ok(());
    };
    let saved = client.state_store().get_custom_value(KEY).await?;
    let names: Names = saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default();
    if let Some(said) = names.get(own) {
        said.say(client);
    }
    let mut heard = HEARD.write().expect("not poisoned");
    heard.insert(own.to_owned(), names);
    Ok(())
}

async fn note(client: &Client, user: &UserId, name: &str, at: u64) -> Result<bool> {
    let Some(own) = client.user_id() else {
        return Ok(false);
    };
    let (is_news, names) = {
        let mut heard = HEARD.write().expect("not poisoned");
        let names = heard.entry(own.to_owned()).or_default();
        (hear(names, user, name, at, there()), names.clone())
    };
    if is_news {
        if user == own
            && let Some(said) = names.get(own)
        {
            said.say(client);
        }
        let names = serde_json::to_vec(&names)?;
        client.state_store().set_custom_value(KEY, names).await?;
    }
    Ok(is_news)
}

/// This user has a new name, or signed in on a new device, and the server said what it is.
pub(crate) async fn call_oneself(client: &Client, name: &str, is_new: bool) -> Result<()> {
    if let Some(own) = client.user_id() {
        // A word of the server's doesn't count more than what another device said.
        let at = if is_new { there() } else { 1 };
        note(client, own, name, at).await?;
    }
    Ok(())
}

/// Tell everyone about the own new name. The next message in each chat would say it, too.
pub(crate) fn tell(client: &Client) {
    let client = client.clone();
    tokio::spawn(async move {
        for room in client.joined_rooms() {
            if room.joined_members_count() < 2 {
                continue;
            }
            if let Err(error) = room.send_raw(NEW_NAME, json!({})).await {
                tracing::warn!("Somebody hears of the new name only later: {error}");
            }
        }
    });
}

/// Without encryption the server could have written it, or let a device say it that isn't theirs.
pub(crate) fn is_from_them(info: &EncryptionInfo) -> bool {
    matches!(
        info.verification_state,
        VerificationState::Verified
            | VerificationState::Unverified(VerificationLevel::UnverifiedIdentity)
    )
}

/// Look at what a message says about its sender.
pub(crate) async fn read(
    client: &Client,
    event: &Raw<AnySyncTimelineEvent>,
    info: Option<&EncryptionInfo>,
) -> Result<bool> {
    let Some(info) = info.filter(|info| is_from_them(info)) else {
        return Ok(false);
    };
    let Ok(Some(content)) = event.get_field::<Value>("content") else {
        return Ok(false);
    };
    let Ok(said) = Said::deserialize(&content[NAME]) else {
        return Ok(false);
    };
    note(client, &info.sender, &said.name, said.at).await
}

/// What a person is called: as they said themselves, or else as the server says.
pub(crate) fn of(room: &Room, user: &UserId, server: Option<&str>) -> Option<String> {
    heard_by(room.own_user_id(), user).or_else(|| server.map(ToOwned::to_owned))
}

pub(crate) fn heard_by(own: &UserId, user: &UserId) -> Option<String> {
    let heard = HEARD.read().expect("not poisoned");
    Some(heard.get(own)?.get(user)?.name.clone())
}

impl Engine {
    /// The interface shows it at once: in the list of chats, and to whoever looks at one.
    pub(crate) async fn somebody_has_a_name(&self, active: &Active) {
        self.emit("trust.identities", json!({ "people": [] }));
        match crate::rooms::room_list(active).await {
            Ok(list) => self.emit("rooms.list", list),
            Err(error) => tracing::warn!("The list of chats has the old names: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::user_id;

    use super::{Names, hear};

    #[test]
    fn the_newest_name_that_somebody_said_counts() {
        let (ann, now) = (user_id!("@ann:x"), 100_000_000);
        let mut names = Names::new();
        assert!(hear(&mut names, ann, " Ann ", 1000, now));
        assert!(!hear(&mut names, ann, "Ann", 2000, now));
        // An older message comes later, or once more.
        for at in [500, 2000] {
            assert!(!hear(&mut names, ann, "Annabel", at, now));
        }
        assert!(hear(&mut names, ann, "Anna", 3000, now));
        // One from tomorrow would stay for ever.
        assert!(!hear(&mut names, ann, "Nobody", now + 3_600_000, now));
        assert!(!hear(&mut names, ann, "  ", 4000, now));
        assert_eq!(names[ann].name, "Anna");
        assert!(hear(&mut names, ann, &"x".repeat(1000), 5000, now));
        assert_eq!(names[ann].name.len(), 100);
    }
}
