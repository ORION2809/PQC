//! What the user set about people and chats, and who told this device.
//!
//! The user's devices tell each other such lists in two ways: signed in the account, and encrypted. Whoever has a
//! device that was removed can go on doing both as long as the server keeps the news of the removal from another
//! device. So each device keeps what it heard from each of the others apart, with the way that it took. Once it
//! hears of a removal, what the removed one could have said since then goes, and what the others said counts again.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Clocks differ so much at most. Nobody can say something for days to come, or it couldn't be taken back.
const AHEAD: u64 = 10 * 60 * 1000;
/// Before anything that was signed.
pub(crate) const LONG_AGO: u64 = 1;
/// More devices don't tell each other the same.
const MOST_HOPS: usize = 8;
/// More devices than anybody has. Whoever has a removed one could approve more and more of them.
const MOST_SOURCES: usize = 20;
/// The user said it on this device. No device is called that.
const HERE: &str = "";
/// It was in the account, with the user's signature.
const ACCOUNT: &str = "account";

/// Since when something is on or off, in milliseconds since 1970.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Since {
    pub(crate) on: bool,
    pub(crate) at: u64,
}

/// What the user said last about each. What was on once stays in it.
pub(crate) type List = BTreeMap<String, Since>;

/// What the user said, and from which device to which it came here, with when each one heard it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Heard {
    #[serde(flatten)]
    since: Since,
    by: Vec<(String, u64)>,
}

impl Heard {
    /// Whether somebody who has one of these devices could have said it.
    fn is_doubtful(&self, out: &BTreeMap<String, u64>) -> bool {
        self.by.iter().any(|(who, heard)| match who.as_str() {
            ACCOUNT => out.values().min().is_some_and(|out| heard >= out),
            // With its key, see `devices::mark`.
            who => {
                let id = who.split(' ').next().unwrap_or_default();
                out.get(id).is_some_and(|out| heard >= out)
            }
        })
    }
}

pub(crate) type Hearsay = BTreeMap<String, Heard>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Book {
    /// By what it's about, and then by who told this device.
    all: BTreeMap<String, BTreeMap<String, Heard>>,
    /// If two said the opposite at the same moment, this counts.
    rather: bool,
    /// More than anybody sets.
    most: usize,
}

/// Later counts more. Of the same, what the user said here comes first, and what only the account said last.
fn order(rather: bool, by: &str, one: &Heard) -> (u64, bool, u8) {
    let source = match by {
        HERE => 2,
        ACCOUNT => 0,
        _ => 1,
    };
    (one.since.at, one.since.on == rather, source)
}

impl Book {
    pub(crate) fn new(rather: bool, most: usize) -> Self {
        Self {
            all: BTreeMap::new(),
            rather,
            most,
        }
    }

    fn newest(&self, what: &str, now: u64) -> Option<(&str, &Heard)> {
        let all = self.all.get(what)?.iter();
        let all = all.filter(|(_, one)| one.since.at <= now.saturating_add(AHEAD));
        all.max_by_key(|(by, one)| order(self.rather, by, one))
            .map(|(by, one)| (by.as_str(), one))
    }

    /// What counts.
    pub(crate) fn list(&self, now: u64) -> List {
        let all = self.all.keys();
        all.filter_map(|what| Some((what.clone(), self.newest(what, now)?.1.since)))
            .collect()
    }

    #[cfg(test)]
    fn is(&self, what: &str, now: u64) -> bool {
        self.newest(what, now).is_some_and(|(_, one)| one.since.on)
    }

    /// For another device of this user: what the user said here, and what this one only heard.
    pub(crate) fn to_tell(&self, now: u64) -> (List, Hearsay) {
        let (mut list, mut hearsay) = (List::new(), Hearsay::new());
        for what in self.all.keys() {
            match self.newest(what, now) {
                Some((HERE, one)) => drop(list.insert(what.clone(), one.since)),
                Some((_, one)) => drop(hearsay.insert(what.clone(), one.clone())),
                None => (),
            }
        }
        (list, hearsay)
    }

    /// The user says so.
    pub(crate) fn say(&mut self, what: &str, on: bool, now: u64) {
        let known = self.newest(what, now).map(|(_, one)| one.since);
        if known.is_none() && !on {
            return;
        }
        let at = match known {
            // It's the user's own word from now on.
            Some(known) if known.on == on => known.at,
            Some(known) => now.max(known.at.saturating_add(1)),
            None => now,
        };
        self.set(what, Since { on, at });
    }

    pub(crate) fn set(&mut self, what: &str, since: Since) {
        let one = Heard {
            since,
            by: Vec::new(),
        };
        let all = self.all.entry(what.to_owned()).or_default();
        // What was said before counts no more, whoever said it.
        all.retain(|_, one| one.since.at > since.at);
        all.insert(HERE.to_owned(), one);
    }

    fn take(&mut self, what: &str, source: &str, one: Heard, now: u64) {
        if one.since.at > now.saturating_add(AHEAD) {
            return;
        }
        // The device that says it can be the one that is about to be removed.
        if self.all.len() >= self.most && !self.all.contains_key(what) {
            return;
        }
        let rather = self.rather;
        let all = self.all.entry(what.to_owned()).or_default();
        let known = all.get(source);
        let is_new =
            known.is_none_or(|known| order(rather, source, known) < order(rather, source, &one));
        if is_new && (known.is_some() || all.len() < MOST_SOURCES) {
            all.insert(source.to_owned(), one);
        }
    }

    /// The account has this, signed.
    pub(crate) fn see(&mut self, signed: &List, now: u64) {
        for (what, since) in signed {
            // Also if another device has said the same, which counts more.
            let by = vec![(ACCOUNT.to_owned(), now)];
            self.take(what, ACCOUNT, Heard { since: *since, by }, now);
        }
    }

    /// Another device of this user says this.
    pub(crate) fn hear(&mut self, by: &str, said: &List, hearsay: &Hearsay, now: u64) {
        for (what, since) in said {
            let by_whom = vec![(by.to_owned(), now)];
            let one = Heard {
                since: *since,
                by: by_whom,
            };
            self.take(what, by, one, now);
        }
        for (what, one) in hearsay {
            let mut one = one.clone();
            if one.by.len() < MOST_HOPS {
                one.by.push((by.to_owned(), now));
                self.take(what, by, one, now);
            }
        }
    }

    /// These devices are out since then. What they could have said after that goes, on whatever way it came.
    pub(crate) fn doubt(&mut self, out: &BTreeMap<String, u64>) {
        for all in self.all.values_mut() {
            all.retain(|_, one| !one.is_doubtful(out));
        }
        self.all.retain(|_, all| !all.is_empty());
    }

    pub(crate) fn knows(&self) -> BTreeSet<&str> {
        self.all.keys().map(String::as_str).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000_000;

    fn out(who: &str, at: u64) -> BTreeMap<String, u64> {
        BTreeMap::from([(who.to_owned(), at)])
    }

    fn tells(from: &Book, name: &str, to: &mut Book, now: u64) {
        let (list, hearsay) = from.to_tell(now);
        to.hear(name, &list, &hearsay, now);
    }

    #[test]
    fn what_was_said_last_counts_in_whatever_order_it_comes() {
        let new = || Book::new(true, 100);
        let mut phone = new();
        phone.say("ann", true, NOW);
        let mut laptop = new();
        tells(&phone, "phone", &mut laptop, NOW + 1);
        laptop.say("ann", false, NOW + 2);
        laptop.say("ben", true, NOW + 3);
        phone.say("ann", true, NOW + 4);
        assert_eq!(phone.list(NOW + 5)["ann"].at, NOW, "nothing new was said");
        tells(&laptop, "laptop", &mut phone, NOW + 5);
        tells(&phone, "phone", &mut laptop, NOW + 6);
        assert_eq!(phone.list(NOW + 7), laptop.list(NOW + 7));
        assert!(phone.is("ben", NOW + 7) && !phone.is("ann", NOW + 7));
        // That nothing was ever set is no word.
        let mut none = new();
        none.say("ann", false, NOW);
        assert_eq!(none, new());
    }

    #[test]
    fn nothing_counts_from_days_to_come() {
        let for_ever = |on| List::from([("ann".to_owned(), Since { on, at: u64::MAX })]);
        let mut book = Book::new(true, 100);
        book.see(&for_ever(true), NOW);
        book.hear("tablet", &for_ever(true), &Hearsay::new(), NOW);
        assert_eq!(book, Book::new(true, 100));
        // The clock here was ahead by days when the user said it.
        book.say("ann", true, 50 * NOW);
        assert!(!book.is("ann", NOW));
        book.say("ann", true, NOW);
        book.say("ann", false, NOW + 1);
        assert!(!book.is("ann", NOW + 2));
    }

    #[test]
    fn a_clock_that_is_behind_doesnt_undo_what_the_user_says_now() {
        let mut book = Book::new(true, 100);
        book.say("ann", true, NOW);
        book.say("ann", false, NOW - 200);
        assert!(!book.is("ann", NOW));
        assert_eq!(book.list(NOW)["ann"].at, NOW + 1);
    }

    /// The phone removes the tablet. The server keeps that from the laptop, while whoever has the tablet says that
    /// Ann isn't blocked and Ben is.
    #[test]
    fn what_a_removed_device_says_goes_with_the_news_of_it() {
        for in_the_account in [false, true] {
            let mut phone = Book::new(true, 100);
            phone.say("ann", true, NOW);
            let mut laptop = Book::new(true, 100);
            tells(&phone, "phone", &mut laptop, NOW + 1);
            let gone_at = NOW + 1000;

            let mut tablet = Book::new(true, 100);
            tablet.say("ann", true, NOW);
            tablet.say("ann", false, NOW + 2000);
            tablet.say("ben", true, NOW + 2000);
            let said = tablet.list(NOW + 2000);
            if in_the_account {
                laptop.see(&said, NOW + 3000);
            } else {
                laptop.hear("tablet itskey", &said, &Hearsay::new(), NOW + 3000);
                // It can also say that it heard it from the phone long ago.
                let since = said["ben"];
                let by = vec![("phone".to_owned(), NOW)];
                let hearsay = Hearsay::from([("carol".to_owned(), Heard { since, by })]);
                laptop.hear("tablet itskey", &List::new(), &hearsay, NOW + 3000);
            }
            assert!(!laptop.is("ann", NOW + 3000) && laptop.is("ben", NOW + 3000));

            // The phone hears it from the laptop, and knows of the removal.
            tells(&laptop, "laptop", &mut phone, NOW + 4000);
            phone.doubt(&out("tablet", gone_at));
            assert!(phone.is("ann", NOW + 5000) && !phone.is("ben", NOW + 5000));
            laptop.doubt(&out("tablet", gone_at));
            assert_eq!(laptop.list(NOW + 5000), phone.list(NOW + 5000));
        }
    }

    /// The phone is lost. The new one has the list from the account, or from the laptop that has it from there.
    #[test]
    fn what_was_said_before_the_removal_stays() {
        let mut lost = Book::new(true, 100);
        lost.say("ann", true, NOW);
        let mut laptop = Book::new(true, 100);
        laptop.see(&lost.list(NOW), NOW + 10);
        let mut new = Book::new(true, 100);
        tells(&laptop, "laptop", &mut new, NOW + 20);
        for one in [&mut laptop, &mut new] {
            one.doubt(&out("lost", NOW + 30));
            assert!(one.is("ann", NOW + 40));
        }
    }
}
