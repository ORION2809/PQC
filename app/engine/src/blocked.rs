//! Whom this user blocked.
//!
//! The list lies on the server, because that keeps back what these people write, and because the
//! user's other devices need it. But then the server could block somebody in the user's name, whose
//! messages wouldn't be seen any more, or let somebody through again whom the user blocked. So the
//! user signs the list, each device keeps its own copy, and only a signed list changes that. If the
//! server has another one, it gets the right one again.
//!
//! Whoever has a device of the user that was removed can go on signing. So the devices also tell each other the
//! list encrypted, see [`crate::lists`].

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

use crate::{
    Active, Engine, Result, clock,
    let_in::right_now,
    lists::{self, Doubts, Hearsay, LONG_AGO, List, Since},
};

/// The user's words and their signature, next to the list that the server goes by.
const SIGNED: &str = "io.github.orion2809.signed";
pub(crate) const KEY: &[u8] = b"nacre.blocked";
/// People sign what they say about a room. This is about none.
const NOWHERE: &str = "!blocked:nacre";
/// Not again and again, if the server doesn't take it.
const SEND_AGAIN: Duration = Duration::from_secs(20);
const LONGEST: Duration = Duration::from_secs(60 * 60);
/// When there was no connection, or this device can't sign yet.
const TRY_AGAIN: Duration = Duration::from_secs(60);
/// More than anybody blocks. The server takes no list without end.
const MOST: usize = 5_000;
/// The user looks through these.
const MOST_ASKED: usize = 200;
/// So often before the pauses get longer.
const AT_FIRST: u32 = 5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Book {
    /// From before each device noted who told it.
    #[serde(default, skip_serializing_if = "List::is_empty")]
    people: List,
    #[serde(default = "nobody")]
    heard: lists::Book,
    /// Whom the user had blocked, as only the server says. They're asked about it.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    said_by_server: BTreeSet<OwnedUserId>,
    /// Whether this was looked at. The server doesn't get to ask twice.
    #[serde(default)]
    asked: bool,
    /// Without it an empty one wouldn't be saved, and the next start would take what the server says.
    #[serde(default)]
    begun: bool,
}

/// At the same moment on two devices: rather blocked.
fn nobody() -> lists::Book {
    lists::Book::new(true, MOST)
}

impl Default for Book {
    fn default() -> Self {
        Self {
            people: List::new(),
            heard: nobody(),
            said_by_server: BTreeSet::new(),
            asked: false,
            begun: false,
        }
    }
}

impl Book {
    /// Whoever was blocked once stays in it, so that every device knows what was said last.
    fn list(&self) -> List {
        self.heard.list(clock::heard_at())
    }

    fn blocked(&self) -> BTreeSet<OwnedUserId> {
        let on = self.list().into_iter().filter(|(_, since)| since.on);
        on.filter_map(|(user, _)| UserId::parse(user).ok())
            .collect()
    }

    /// Whoever starts over has a new identity, and nobody can tell any more whether the old one blocked these
    /// people. To say nothing would let all of them write again.
    fn ask_about(&mut self, there: &BTreeSet<OwnedUserId>) {
        let known = self.heard.knows();
        let mut unclear = self.said_by_server.clone();
        if !self.asked {
            unclear.extend(there.iter().take(MOST).cloned());
        }
        unclear.retain(|user| !known.contains(user.as_str()));
        self.said_by_server = unclear;
        self.asked = true;
    }

    /// Whom the account says that the user blocked later than what is known here.
    fn ask_about_newer(&mut self, signed: &List, now: u64) {
        let known = self.list();
        let is_newer = |(user, there): &(&String, &Since)| {
            let here = known.get(*user);
            there.on && there.at <= now && here.is_none_or(|here| !here.on && here.at < there.at)
        };
        let newer = signed.iter().filter(is_newer).take(MOST_ASKED);
        let newer = newer.filter_map(|(user, _)| UserId::parse(user.as_str()).ok());
        self.said_by_server.extend(newer);
    }

    /// Whoever was blocked, and nobody is left who says so, is asked about, too.
    fn doubt(&mut self, doubts: &Doubts) {
        let unclear = self.heard.doubt(doubts, clock::heard_at()).into_iter();
        let unclear = unclear.filter_map(|user| UserId::parse(user).ok());
        self.said_by_server.extend(unclear);
    }

    /// Of those whom the user was shown. Whoever is left comes next.
    fn answer(&mut self, shown: &[OwnedUserId], keep: &[OwnedUserId], now: u64) {
        for user in shown {
            if self.said_by_server.remove(user) {
                // Also the no, or an older device that is approved later would block them again.
                let on = keep.contains(user);
                self.heard.set(user.as_str(), Since { on, at: now });
            }
        }
    }
}

/// What lies on the server.
#[derive(Default)]
struct There {
    people: BTreeSet<OwnedUserId>,
    /// Only if this user signed it.
    signed: Option<List>,
}

fn nowhere() -> OwnedRoomId {
    RoomId::parse(NOWHERE).expect("this is one")
}

async fn load(client: &Client) -> Result<Option<Book>> {
    let saved = client.state_store().get_custom_value(KEY).await?;
    let Some(saved) = saved else { return Ok(None) };
    let mut book: Book = serde_json::from_slice(&saved)?;
    for (user, since) in std::mem::take(&mut book.people) {
        book.heard.set(&user, since);
    }
    Ok(Some(book))
}

/// Change the copy here, and what the app goes by.
async fn change(client: &Client, change: impl FnOnce(&mut Book)) -> Result<Book> {
    static TURN: Mutex<()> = Mutex::const_new(());
    let _turn = TURN.lock().await;
    let before = load(client).await?.unwrap_or_default();
    let mut book = before.clone();
    if let Some(now) = clock::there_for_sure() {
        book.heard.settle_clock(now);
    }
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
        // Only this once, and never what the server shows to a device that has just signed in: that one
        // would sign it, and then it would count on all the others.
        change(client, |book| {
            book.begun = true;
            let since = Since {
                on: true,
                at: LONG_AGO,
            };
            for user in list.keys() {
                book.heard.set(user.as_str(), since);
            }
        })
        .await?;
        return Ok(());
    }
    // The app can have been closed between the two halves of the last change.
    change(client, |_| ()).await.map(drop)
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
    let words = serde_json::to_string(&book.list())?;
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
///
/// `is_removing` if the user is just removing a device here. Until that's done, what the account has counts.
async fn settle(client: &Client, is_removing: bool) -> Result<Done> {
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
    let is_any_out = crate::devices::is_any_out(client).await?
        || !is_removing && !crate::devices::on_their_way_out(client).await?.is_empty();
    // The others say by themselves what they know, if there are any.
    let is_alone = crate::trust::devices_to_tell(client).await?.is_empty();
    let is_new = crate::own::is_being_told(client).await? && !is_alone;
    let is_unclear = there.signed.is_none() || is_any_out;
    if is_any_out
        && !is_alone
        && let Some(signed) = &there.signed
    {
        let (often, pause) = crate::own::HEAR_IT_FIRST;
        for _ in 0..often {
            let here = load(client).await?.unwrap_or_default().list();
            if !crate::own::says_newer(signed, &here) {
                break;
            }
            tokio::time::sleep(pause).await;
        }
    }
    let is_back = crate::own::is_back_after_long(client).await;
    let heard_at = clock::heard_at();
    let book = change(client, |book| {
        if let Some(signed) = there.signed.as_ref().filter(|_| !is_any_out) {
            book.heard.see(signed, heard_at);
            book.asked = true;
            book.said_by_server.clear();
        }
        if !is_unclear || !is_new {
            book.ask_about(&there.people);
        }
        // Nobody else is there to say it, and this app may have been put back to an older state. Otherwise this one
        // would let somebody write again whom the user blocked since.
        // The same if the others say nothing, and what they said is gone from the server by now.
        if let Some(signed) = there
            .signed
            .as_ref()
            .filter(|_| is_any_out && (is_alone || is_back))
        {
            book.ask_about_newer(signed, heard_at);
        }
    })
    .await?;
    if !book.asked {
        return Ok(Done::Later);
    }
    if !book.said_by_server.is_empty() {
        // Another device is about to say it.
        return Ok(if is_new { Done::Later } else { Done::Asks });
    }
    // Also if nobody was ever blocked. Then a new device of theirs sees that it's so.
    if there.people == book.blocked() && there.signed.as_ref() == Some(&book.list()) {
        return Ok(Done::Same);
    }
    // Another device signed something else, so it may have missed what this one said, and won't believe the
    // account either.
    if is_any_out && there.signed.is_some() {
        crate::own::tell_about_lists_again(client).await?;
    }
    Ok(if send(client, &book).await? {
        Done::Sent
    } else {
        Done::Later
    })
}

/// Before a device is removed: what it signed doesn't count any more then, nor what any other one did.
pub(crate) async fn take_in_note(client: &Client) {
    if let Err(error) = settle(client, true).await {
        tracing::warn!("The list in the account wasn't read before a device was removed: {error}");
    }
}

/// This user blocks somebody, or lets them write again. The server hears of it as soon as it can.
pub(crate) async fn block(active: &Active, user: &UserId, on: bool) -> Result<()> {
    // Before it as well, should the app be closed in between.
    crate::own::note_lists(&active.client).await?;
    change(&active.client, |book| {
        book.said_by_server.remove(user);
        book.heard
            .say(user.as_str(), on, right_now(), clock::heard_at());
    })
    .await?;
    crate::own::tell_about_lists(&active.client).await?;
    active.blocked.notify_one();
    Ok(())
}

/// Also whoever isn't blocked any more. First what the user said here, then what this device only heard.
pub(crate) async fn all(client: &Client) -> Result<(List, Hearsay)> {
    let book = load(client).await?.unwrap_or_default();
    Ok(book.heard.to_tell(clock::heard_at()))
}

/// Another device of this user says this.
pub(crate) async fn hear(active: &Active, by: &str, said: &List, hearsay: &Hearsay) -> Result<()> {
    let client = &active.client;
    let doubts = crate::devices::doubts(client).await?;
    // Whatever isn't somebody's address stands nowhere, and nobody could take it out.
    let is_somebody = |(user, _): &(&String, &_)| UserId::parse(user.as_str()).is_ok();
    let said: List = said
        .iter()
        .filter(is_somebody)
        .map(|(user, one)| (user.clone(), *one))
        .collect();
    let hearsay: Hearsay = hearsay
        .iter()
        .filter(|(user, _)| UserId::parse(user.as_str()).is_ok())
        .map(|(user, one)| (user.clone(), one.clone()))
        .collect();
    let before = load(client).await?.unwrap_or_default();
    let before = (before.list(), before.said_by_server);
    let now = clock::heard_at();
    let book = change(client, |book| {
        book.heard.hear(by, &said, &hearsay, &doubts, now);
        let known = book.heard.knows();
        book.said_by_server
            .retain(|user| !known.contains(user.as_str()));
    })
    .await?;
    if (book.list(), book.said_by_server) != before {
        active.blocked.notify_one();
    }
    Ok(())
}

/// A device was removed, by the user on this one (`is_here`) or on another one.
pub(crate) async fn doubt(active: &Active, doubts: &Doubts, is_here: bool) -> Result<()> {
    change(&active.client, |book| {
        book.doubt(doubts);
        if is_here {
            book.heard.confirm(clock::heard_at());
        }
    })
    .await?;
    active.blocked.notify_one();
    Ok(())
}

pub(crate) async fn people(client: &Client) -> Result<Vec<OwnedUserId>> {
    let book = load(client).await?.unwrap_or_default();
    Ok(book.blocked().into_iter().collect())
}

/// Those of whom only the server says that the user had blocked them.
pub(crate) async fn unclear(client: &Client) -> Result<Vec<OwnedUserId>> {
    // Another device is about to say it. Who answers “unblock” meanwhile would unblock them everywhere.
    if crate::own::is_being_told(client).await?
        && !crate::trust::devices_to_tell(client).await?.is_empty()
    {
        return Ok(Vec::new());
    }
    let book = load(client).await?.unwrap_or_default();
    Ok(book.said_by_server.into_iter().take(MOST_ASKED).collect())
}

/// The user was shown some of them, and these stay blocked.
pub(crate) async fn answer(
    active: &Active,
    shown: &[OwnedUserId],
    keep: &[OwnedUserId],
) -> Result<()> {
    crate::own::note_lists(&active.client).await?;
    change(&active.client, |book| book.answer(shown, keep, right_now())).await?;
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
            let mut sent = 0;
            let mut shown = None;
            loop {
                let Some(active) = weak.upgrade() else { return };
                Engine::look_whether_blocked(&active).await;
                let settled = settle(&active.client, false).await;
                // For what is open on the screen, also when another device said it.
                let now = people(&active.client).await.ok();
                if now.is_some() && now != shown {
                    if shown.is_some() {
                        engine.emit("people.blocked", json!({ "people": now }));
                    }
                    shown = now;
                }
                drop(active);
                let asks = matches!(settled, Ok(Done::Asks));
                // Also once another device has said it.
                if (asks || std::mem::replace(&mut asked, asks))
                    && let Ok(state) = engine.state().await
                {
                    engine.emit("app.state", state);
                }
                let wait = match settled {
                    Ok(Done::Same | Done::Asks) => {
                        sent = 0;
                        Duration::MAX
                    }
                    Ok(Done::Sent) => {
                        // Not again at once, whatever the server answers to that. Whoever has a removed
                        // device, or an older app, could go on writing something else.
                        let pause = SEND_AGAIN * 2_u32.pow(sent.max(AT_FIRST).min(13) - AT_FIRST);
                        sent += 1;
                        let _ = tokio::time::timeout(LONGEST.min(pause), said.notified()).await;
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

    /// The list at the server can be newer than an app that was put back.
    #[test]
    fn whom_the_user_blocked_since_is_asked_about() {
        let mut book = Book::default();
        for user in ["@ann:x", "@ben:x"] {
            book.heard.say(user, true, 30, 50);
            book.heard.say(user, false, 50, 50);
        }
        book.heard.say("@carol:x", true, 50, 50);
        let on = |at| Since { on: true, at };
        let signed = [
            ("@ann:x", on(40)),
            ("@ben:x", on(60)),
            ("@carol:x", on(60)),
            ("@dora:x", on(60)),
            ("@eve:x", on(2_000)),
            ("@zoe:x", Since { on: false, at: 60 }),
        ];
        let signed = signed.map(|(user, since)| (user.to_owned(), since));
        book.ask_about_newer(&signed.into(), 1_000);
        let asked = ["@ben:x", "@dora:x"].map(|user| UserId::parse(user).unwrap());
        assert_eq!(book.said_by_server, asked.into());

        let many = (0..300).map(|one| (format!("@somebody{one}:x"), on(60)));
        let mut book = Book::default();
        book.ask_about_newer(&many.collect(), 1_000);
        assert_eq!(book.said_by_server.len(), MOST_ASKED);
    }

    #[test]
    fn whom_only_the_server_calls_blocked_is_asked_about() {
        let (ann, ben) = (user_id!("@ann:x"), user_id!("@ben:x"));
        let there = BTreeSet::from([ann.to_owned(), ben.to_owned()]);
        let shown = [ann.to_owned(), ben.to_owned()];
        let mut book = Book::default();
        book.ask_about(&there);
        assert_eq!(book.said_by_server.len(), 2);
        assert!(book.blocked().is_empty());
        let (mut none, mut half) = (book.clone(), book.clone());
        book.answer(&shown, &[ann.to_owned()], 100);
        book.ask_about(&there);
        assert!(book.said_by_server.is_empty());
        assert_eq!(book.blocked(), [ann.to_owned()].into());
        // Nobody asks twice, whatever the server says.
        none.answer(&shown, &[], 100);
        none.ask_about(&[user_id!("@carol:x").to_owned()].into());
        assert!(none.said_by_server.is_empty() && none.blocked().is_empty());
        // Whoever wasn't shown yet comes next.
        half.answer(&shown[..1], &shown[..1], 100);
        half.ask_about(&there);
        assert_eq!(half.said_by_server, [ben.to_owned()].into());
        // This device knows it itself.
        let mut known = Book::default();
        known.heard.say(ben.as_str(), true, 50, 50);
        known.ask_about(&there);
        assert_eq!(known.said_by_server, [ann.to_owned()].into());
    }

    #[test]
    fn a_list_from_before_is_still_read() {
        let old =
            r#"{"people":{"@ann:x":{"on":true,"at":5},"@ben:x":{"on":false,"at":7}},"asked":true}"#;
        let old: Book = serde_json::from_str(old).unwrap();
        assert_eq!(old.people.len(), 2);
        assert!(old.asked && old.heard == nobody());
    }

    mod order {
        use crate::dice::Dice;
        use matrix_sdk::ruma::{OwnedUserId, UserId};

        use super::super::{BTreeSet, Book, Doubts, Hearsay, List, Since};

        #[derive(Clone, Debug)]
        enum Step {
            /// The account says that these are blocked, and nobody signed it.
            There,
            Heard(&'static str, OwnedUserId, Since),
        }

        /// Whom the user is asked about, and who is blocked, whichever comes first.
        #[test]
        fn whom_the_user_is_asked_about_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0021);
            let people = ["ann", "ben", "eve"];
            let people = people.map(|name| UserId::parse(format!("@{name}:x")).unwrap());
            for case in 0..3_000 {
                let there = (0..dice.roll(4)).map(|_| dice.one_of(&people));
                let there: BTreeSet<_> = there.collect();
                let mut all = vec![Step::There];
                for _ in 0..1 + dice.roll(4) {
                    let since = Since {
                        on: dice.roll(2) == 0,
                        at: 1 + dice.roll(4),
                    };
                    let by = dice.one_of(&["phone", "tablet"]);
                    all.push(Step::Heard(by, dice.one_of(&people), since));
                }
                let mut looks = || {
                    let mut book = Book::default();
                    for step in dice.shuffled(&all) {
                        match step {
                            Step::There => book.ask_about(&there),
                            // As in `hear`.
                            Step::Heard(by, user, since) => {
                                let said = List::from([(user.to_string(), since)]);
                                let (nothing, doubts) = (Hearsay::new(), Doubts::default());
                                book.heard.hear(by, &said, &nothing, &doubts, 1_000);
                                let known = book.heard.knows();
                                book.said_by_server
                                    .retain(|user| !known.contains(user.as_str()));
                            }
                        }
                    }
                    (book.list(), book.said_by_server, book.asked)
                };
                assert_eq!(looks(), looks(), "{case}: {there:?} {all:?}");
            }
        }
    }
}
