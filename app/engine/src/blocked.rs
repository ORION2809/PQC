//! Whom this user blocked.
//!
//! The list lies on the server, because that keeps back what these people write, and because the
//! user's other devices need it. But then the server could block somebody in the user's name, whose
//! messages wouldn't be seen any more, or let somebody through again whom the user blocked. So the
//! user signs the list, each device keeps its own copy, and only a signed list changes that. If the
//! server has another one, it gets the right one again.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use matrix_sdk::{
    Client,
    ruma::{
        OwnedRoomId, OwnedUserId, RoomId, UserId,
        events::{
            GlobalAccountDataEventType,
            ignored_user_list::{IgnoredUserListEvent, IgnoredUserListEventContent},
        },
        serde::Raw,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

use crate::{Active, Engine, Result, let_in::right_now};

/// The user's words and their signature, next to the list that the server goes by.
const SIGNED: &str = "io.github.orion2809.signed";
const KEY: &[u8] = b"nacre.blocked";
/// People sign what they say about a room. This is about none.
const NOWHERE: &str = "!blocked:nacre";
/// Not again and again, if the server doesn't take it.
const SEND_AGAIN: Duration = Duration::from_secs(20);
/// When there was no connection, or this device can't sign yet.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// Clocks differ so much at most. Nobody can say something for days to come, or it couldn't be taken back.
const AHEAD: u64 = 10 * 60 * 1000;
/// More than anybody blocks. The server takes no list without end.
const MOST: usize = 5_000;
/// The user looks through these.
const MOST_ASKED: usize = 200;
/// Before anything that was signed.
const LONG_AGO: u64 = 1;

/// Since when somebody is blocked or isn't any more, in milliseconds since 1970.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Since {
    on: bool,
    at: u64,
}

/// Whoever was blocked once stays in it, so that every device knows what was said last.
pub(crate) type People = BTreeMap<OwnedUserId, Since>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Book {
    people: People,
    /// Whether this device has seen what the server has. Until then a list counts that nobody
    /// signed: it can be from before there was a signature.
    asked: bool,
    /// Whom the user had blocked, as only the server says. They're asked about it.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    said_by_server: BTreeSet<OwnedUserId>,
    /// The user answered that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    answered: bool,
}

impl Book {
    fn blocked(&self) -> BTreeSet<OwnedUserId> {
        let on = self.people.iter().filter(|(_, since)| since.on);
        on.map(|(user, _)| user.clone()).collect()
    }

    /// Whoever starts over has a new identity, and nobody can tell any more whether the old one blocked these
    /// people. To say nothing would let all of them write again.
    fn ask_about(&mut self, there: &There) {
        let is_unclear = there.signed.is_none() && self.people.is_empty() && !self.answered;
        self.said_by_server = match is_unclear {
            true => there.people.iter().take(MOST_ASKED).cloned().collect(),
            false => BTreeSet::new(),
        };
    }

    fn answer(&mut self, keep: &[OwnedUserId], now: u64) {
        for user in std::mem::take(&mut self.said_by_server) {
            // Also the no, or an older device that is approved later would block them again.
            let on = keep.contains(&user);
            self.people.insert(user, Since { on, at: now });
        }
        self.answered = true;
    }

    /// What was said last about somebody counts.
    fn take_in(&mut self, others: &People, now: u64) {
        let counts = |since: &&Since| since.at <= now.saturating_add(AHEAD);
        for (user, since) in others {
            let known = self.people.get(user).filter(counts);
            if !counts(&since) {
                continue;
            }
            // The device that says it can be the one that is about to be removed.
            if self.people.len() >= MOST && !self.people.contains_key(user) {
                continue;
            }
            // At the same moment on two devices: rather blocked.
            if known.is_none_or(|known| (known.at, known.on) < (since.at, since.on)) {
                self.people.insert(user.clone(), *since);
            }
        }
    }

    fn say(&mut self, user: &UserId, on: bool, now: u64) {
        let known = self.people.get(user).copied();
        if known.is_some_and(|known| known.on == on) || known.is_none() && !on {
            return;
        }
        let known = known.filter(|known| known.at <= now.saturating_add(AHEAD));
        let at = known.map_or(now, |known| now.max(known.at.saturating_add(1)));
        self.people.insert(user.to_owned(), Since { on, at });
    }
}

/// What lies on the server.
#[derive(Default)]
struct There {
    people: BTreeSet<OwnedUserId>,
    /// Only if this user signed it.
    signed: Option<People>,
}

fn nowhere() -> OwnedRoomId {
    RoomId::parse(NOWHERE).expect("this is one")
}

async fn load(client: &Client) -> Result<Option<Book>> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    Ok(saved
        .map(|saved| serde_json::from_slice(&saved))
        .transpose()?)
}

/// Change the copy here, and what the app goes by.
async fn change(client: &Client, change: impl FnOnce(&mut Book)) -> Result<Book> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let before = load(client).await?.unwrap_or_default();
    let mut book = before.clone();
    change(&mut book);
    if book != before {
        let saved = serde_json::to_vec(&book)?;
        client.state_store().set_custom_value(KEY, saved).await?;
    }
    client
        .set_ignored_users(book.blocked().into_iter().collect())
        .await?;
    Ok(book)
}

/// To be called when an account is opened, before any news come.
pub(crate) async fn start(client: &Client) -> Result<()> {
    client.hold_ignored_users();
    if load(client).await?.is_none() {
        // From before the list was signed.
        let list = client
            .account()
            .account_data::<IgnoredUserListEventContent>()
            .await?;
        let list = list.map(|list| list.deserialize()).transpose()?;
        let list = list.map(|list| list.ignored_users).unwrap_or_default();
        let people = from_before(list.into_keys());
        // Only this once, and never what the server shows to a device that has just signed in: that one
        // would sign it, and then it would count on all the others.
        change(client, |book| {
            book.take_in(&people, right_now());
            book.asked = true;
        })
        .await?;
        return Ok(());
    }
    // The app can have been closed between the two halves of the last change.
    change(client, |_| ()).await.map(drop)
}

fn from_before(people: impl IntoIterator<Item = OwnedUserId>) -> People {
    let since = Since {
        on: true,
        at: LONG_AGO,
    };
    people.into_iter().map(|user| (user, since)).collect()
}

async fn ask(client: &Client) -> Result<There> {
    let kind = GlobalAccountDataEventType::IgnoredUserList;
    let list = client.account().fetch_account_data(kind).await?;
    let Some(list) = list else {
        return Ok(There::default());
    };
    let list: Value = list.deserialize_as_unchecked()?;
    let people = list["ignored_users"].as_object();
    let people = people.into_iter().flat_map(|people| people.keys());
    let people = people
        .filter_map(|user| UserId::parse(user.as_str()).ok())
        .collect();
    let signed = &list[SIGNED];
    let (Some(words), Some(signature), Some(own)) = (
        signed["words"].as_str(),
        signed["signature"].as_str(),
        client.user_id(),
    ) else {
        return Ok(There {
            people,
            signed: None,
        });
    };
    let encryption = client.encryption();
    let is_theirs = encryption
        .are_words_of(own, &nowhere(), words, signature)
        .await;
    let signed = serde_json::from_str(words).ok().filter(|_| is_theirs);
    Ok(There { people, signed })
}

/// Returns whether the server has it. Not if this device can't sign for the user yet.
async fn send(client: &Client, book: &Book) -> Result<bool> {
    let words = serde_json::to_string(&book.people)?;
    let signature = client.encryption().sign_words(&nowhere(), &words).await;
    let Some(signature) = signature else {
        return Ok(false);
    };
    let people: BTreeMap<_, _> = book
        .blocked()
        .into_iter()
        .map(|user| (user, json!({})))
        .collect();
    let list = json!({
        "ignored_users": people,
        SIGNED: { "words": words, "signature": signature },
    });
    let kind = GlobalAccountDataEventType::IgnoredUserList;
    let list = Raw::new(&list)?.cast_unchecked();
    client.account().set_account_data_raw(kind, list).await?;
    Ok(true)
}

enum Done {
    /// The server has what this device has.
    Same,
    /// It has it now.
    Sent,
    /// The user is asked first.
    Asks,
    Later,
}

/// Take what the user's other devices said, and see that the server has the same.
async fn settle(client: &Client) -> Result<Done> {
    let Some(own) = client.user_id() else {
        return Ok(Done::Later);
    };
    let there = ask(client).await?;
    let encryption = client.encryption();
    // Without the identity nobody can tell whose words these are.
    if there.signed.is_none() && encryption.get_user_identity(own).await?.is_none() {
        return Ok(Done::Later);
    }
    // Before this device is approved it doesn't believe them either, and would ask about people whom the user
    // surely blocked.
    let device = encryption.get_own_device().await?;
    if !device.is_some_and(|device| device.is_cross_signed_by_owner()) {
        return Ok(Done::Later);
    }
    // Whoever has a device that was removed can go on signing such lists. The others say it encrypted then.
    let is_any_out = crate::devices::is_any_out(client).await?;
    let book = change(client, |book| {
        if let Some(signed) = there.signed.as_ref().filter(|_| !is_any_out) {
            book.take_in(signed, right_now());
        }
        book.ask_about(&there);
    })
    .await?;
    if !book.said_by_server.is_empty() {
        return Ok(Done::Asks);
    }
    // Also if nobody was ever blocked. Then a new device of theirs sees that it's so.
    let same = there.people == book.blocked() && there.signed.as_ref() == Some(&book.people);
    if same {
        return Ok(Done::Same);
    }
    Ok(if send(client, &book).await? {
        Done::Sent
    } else {
        Done::Later
    })
}

/// This user blocks somebody, or lets them write again. The server hears of it as soon as it can.
pub(crate) async fn block(active: &Active, user: &UserId, on: bool) -> Result<()> {
    change(&active.client, |book| book.say(user, on, right_now())).await?;
    crate::own::tell_about_lists(&active.client).await?;
    active.blocked.notify_one();
    Ok(())
}

/// Also whoever isn't blocked any more.
pub(crate) async fn all(client: &Client) -> Result<People> {
    Ok(load(client).await?.unwrap_or_default().people)
}

/// Another device of this user knows this.
pub(crate) async fn hear(active: &Active, people: &People) -> Result<()> {
    change(&active.client, |book| book.take_in(people, right_now())).await?;
    active.blocked.notify_one();
    Ok(())
}

pub(crate) async fn people(client: &Client) -> Result<Vec<OwnedUserId>> {
    let book = load(client).await?.unwrap_or_default();
    Ok(book.blocked().into_iter().collect())
}

/// Those of whom only the server says that the user had blocked them.
pub(crate) async fn unclear(client: &Client) -> Result<Vec<OwnedUserId>> {
    let book = load(client).await?.unwrap_or_default();
    Ok(book.said_by_server.into_iter().collect())
}

/// The user looked at them, and these stay blocked.
pub(crate) async fn answer(active: &Active, keep: &[OwnedUserId]) -> Result<()> {
    change(&active.client, |book| book.answer(keep, right_now())).await?;
    crate::own::tell_about_lists(&active.client).await?;
    active.blocked.notify_one();
    Ok(())
}

impl Engine {
    pub(crate) fn watch_blocked(&self, active: &Arc<Active>) {
        let news = Arc::new(Notify::new());
        let heard = news.clone();
        let on_news = move |_: Raw<IgnoredUserListEvent>| {
            heard.notify_one();
            async {}
        };
        active.client.add_event_handler(on_news);
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        let said = active.blocked.clone();
        active.spawn(async move {
            let mut asked = false;
            loop {
                let Some(active) = weak.upgrade() else { return };
                let settled = settle(&active.client).await;
                drop(active);
                let asks = matches!(settled, Ok(Done::Asks));
                // Also once another device has said it.
                if (asks || std::mem::replace(&mut asked, asks))
                    && let Ok(state) = engine.state().await
                {
                    engine.emit("app.state", state);
                }
                let wait = match settled {
                    Ok(Done::Same | Done::Asks) => Duration::MAX,
                    Ok(Done::Sent) => {
                        // Not again at once, whatever the server answers to that.
                        let _ = tokio::time::timeout(SEND_AGAIN, said.notified()).await;
                        continue;
                    }
                    Ok(Done::Later) => TRY_AGAIN,
                    Err(error) => {
                        tracing::warn!("The server wasn't asked who is blocked: {error}");
                        TRY_AGAIN
                    }
                };
                let anything = async {
                    tokio::select! { _ = said.notified() => {}, _ = news.notified() => {} }
                };
                let _ = tokio::time::timeout(wait, anything).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::user_id;

    use super::*;

    #[test]
    fn what_was_said_last_counts_in_whatever_order_it_comes() {
        let (ann, ben) = (user_id!("@ann:x"), user_id!("@ben:x"));
        let mut phone = Book::default();
        phone.say(ann, true, 100);
        let mut laptop = phone.clone();
        laptop.say(ann, false, 200);
        laptop.say(ben, true, 210);
        phone.say(ann, true, 205);
        assert_eq!(phone.people[ann].at, 100, "nothing new was said");

        let (mut one, mut other) = (phone.clone(), laptop.clone());
        one.take_in(&laptop.people, 300);
        other.take_in(&phone.people, 300);
        assert_eq!(one, other);
        assert_eq!(one.blocked(), BTreeSet::from([ben.to_owned()]));
        // An older list that the server shows once more changes nothing.
        let before = one.clone();
        one.take_in(&phone.people, 300);
        assert_eq!(one, before);
    }

    #[test]
    fn whom_only_the_server_calls_blocked_is_asked_about() {
        let (ann, ben) = (user_id!("@ann:x"), user_id!("@ben:x"));
        let there = There {
            people: [ann.to_owned(), ben.to_owned()].into(),
            signed: None,
        };
        let mut book = Book::default();
        book.ask_about(&there);
        assert_eq!(book.said_by_server.len(), 2);
        assert!(book.blocked().is_empty());
        let mut none = book.clone();
        book.answer(&[ann.to_owned()], 100);
        book.ask_about(&there);
        assert!(book.said_by_server.is_empty());
        assert_eq!(book.blocked(), [ann.to_owned()].into());
        // Nobody asks twice, whatever the server says.
        none.answer(&[], 100);
        none.ask_about(&there);
        assert!(none.said_by_server.is_empty() && none.blocked().is_empty());
        // This device knows it itself.
        let mut known = Book::default();
        known.say(ben, true, 50);
        known.ask_about(&there);
        assert!(known.said_by_server.is_empty());
    }

    /// Whoever had one of the user's devices blocks a friend of theirs for all times.
    #[test]
    fn nobody_is_blocked_from_days_to_come() {
        let ann = user_id!("@ann:x");
        let for_ever = People::from([(
            ann.to_owned(),
            Since {
                on: true,
                at: u64::MAX,
            },
        )]);
        let mut book = Book::default();
        book.take_in(&for_ever, 1_000);
        assert!(book.blocked().is_empty());
        // It's here from before that was looked at.
        book.people = for_ever.clone();
        book.say(ann, false, 2_000);
        assert_eq!(book.people[ann].at, 2_000);
        book.take_in(&for_ever, 3_000);
        assert!(book.blocked().is_empty());
        let mut other = Book::default();
        other.people = for_ever;
        other.take_in(&book.people, 3_000);
        assert!(other.blocked().is_empty());
    }

    #[test]
    fn a_clock_that_is_behind_doesnt_undo_what_the_user_says_now() {
        let ann = user_id!("@ann:x");
        let mut book = Book::default();
        book.say(ann, true, 500);
        book.say(ann, false, 300);
        assert!(book.blocked().is_empty());
        assert_eq!(book.people[ann].at, 501);
        // Only signed words are later than those from before there was a signature.
        book.take_in(&from_before([ann.to_owned()]), 600);
        assert!(book.blocked().is_empty());
    }
}
