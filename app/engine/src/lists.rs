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
/// On so many ways at most the same word of one device is kept.
const MOST_WAYS: usize = 4;
/// A chat or a person with what it's about, or a device with its key.
const LONGEST: usize = 512;
/// The devices that one word came through, all together.
const LONGEST_WAY: usize = 1500;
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

/// The devices that a word came through, with when each one heard it.
type Way = Vec<(String, u64)>;

/// The shortest counts first, and on each device the same one.
fn length(way: &Way) -> (usize, Vec<String>) {
    (way.len(), way.iter().map(|(who, _)| who.clone()).collect())
}

/// What the user said, and from which device to which it came here, with when each one heard it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Heard {
    #[serde(flatten)]
    since: Since,
    by: Vec<(String, u64)>,
    /// The same word from the same device, on other ways. When one of those on a way was removed, the others still
    /// count. This device doesn't pass them on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ways: Vec<Way>,
    /// It's off now, and the same device said before that it was on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    was_on: bool,
}

impl Heard {
    /// Whether somebody who has a removed device could have said it.
    fn is_doubtful(&self, doubts: &Doubts) -> bool {
        is_doubtful(&self.by, doubts)
    }

    /// The ways through somebody who has a removed device go. Says whether one is left.
    fn without_doubtful(&mut self, doubts: &Doubts) -> bool {
        self.ways.retain(|way| !is_doubtful(way, doubts));
        if is_doubtful(&self.by, doubts) {
            if self.ways.is_empty() {
                return false;
            }
            self.by = self.ways.remove(0);
        }
        true
    }

    /// The same word came on this way too.
    fn came_by(&mut self, way: Way) {
        let mut all = std::mem::take(&mut self.ways);
        all.push(std::mem::take(&mut self.by));
        // When it came first counts.
        if !all.iter().any(|one| length(one) == length(&way)) {
            all.push(way);
        }
        all.sort_by_key(length);
        all.truncate(MOST_WAYS);
        self.by = all.remove(0);
        self.ways = all;
    }

    /// Nobody has names that are so long. Many of them wouldn't fit into a message to the other devices.
    fn fits(&self) -> bool {
        let long: usize = self.by.iter().map(|(who, _)| who.len()).sum();
        let is_plain = |who: &str| who.len() <= LONGEST && !who.contains(char::is_control);
        self.by.len() < MOST_HOPS
            && long <= LONGEST_WAY
            && self.by.iter().all(|(who, _)| is_plain(who))
    }
}

fn is_doubtful(way: &Way, doubts: &Doubts) -> bool {
    way.iter().any(|(who, heard)| doubts.is_about(who, *heard))
}

/// Whose words count no more.
#[derive(Clone, Debug, Default)]
pub(crate) struct Doubts {
    /// The devices that were removed, and since when, by the server's clock.
    pub(crate) out: BTreeMap<String, u64>,
    /// Those that the user knows, by their marks, also from before. Whoever has a removed one can approve more, and
    /// the server can hide these from this device.
    pub(crate) clear: BTreeSet<String>,
}

impl Doubts {
    pub(crate) fn is_about(&self, who: &str, heard: u64) -> bool {
        // With its key, see `devices::mark`.
        let id = crate::devices::id_in(who);
        let since = match (self.out.get(id), self.out.values().min()) {
            (Some(since), _) => Some(since),
            (None, first) if who == ACCOUNT || !self.clear.contains(who) => first,
            _ => None,
        };
        since.is_some_and(|since| heard >= *since)
    }
}

pub(crate) type Hearsay = BTreeMap<String, Heard>;

/// The devices that these came from.
pub(crate) fn tellers(hearsay: &Hearsay) -> BTreeSet<String> {
    let all = hearsay.values().flat_map(|one| &one.by);
    all.map(|(who, _)| who.clone())
        .filter(|who| who != ACCOUNT)
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Book {
    /// By what it's about, and then by who told this device.
    all: BTreeMap<String, BTreeMap<String, Heard>>,
    /// If two said the opposite at the same moment, this counts.
    rather: bool,
    /// More than anybody sets. From each of the others this one takes so many, and as many that it only heard: one
    /// that names thousands doesn't keep out what the rest say.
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
        let all = all.filter(|(by, one)| *by == HERE || one.since.at <= now.saturating_add(AHEAD));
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
                Some((_, one)) => {
                    let one = Heard {
                        ways: Vec::new(),
                        ..one.clone()
                    };
                    hearsay.insert(what.clone(), one);
                }
                None => (),
            }
        }
        (list, hearsay)
    }

    /// The user says so `now`. If the clock here is behind by days, that can be before `latest`.
    pub(crate) fn say(&mut self, what: &str, on: bool, now: u64, latest: u64) {
        let known = self.newest(what, now.max(latest)).map(|(_, one)| one.since);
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
            was_on: false,
            ways: Vec::new(),
        };
        let all = self.all.entry(what.to_owned()).or_default();
        // What was said before counts no more, whoever said it.
        all.retain(|_, one| one.since.at > since.at);
        all.insert(HERE.to_owned(), one);
    }

    /// How many more this device takes from there.
    fn left(&self, source: &str, is_hearsay: bool) -> usize {
        let all = self.all.values().filter_map(|all| all.get(source));
        let all = all.filter(|one| (one.by.len() > 1) == is_hearsay);
        self.most.saturating_sub(all.count())
    }

    fn take(&mut self, what: &str, source: &str, one: Heard, now: u64, left: &mut usize) {
        if one.since.at > now.saturating_add(AHEAD) || what.len() > LONGEST {
            return;
        }
        let known = self.all.get(what);
        if !known.is_some_and(|all| all.contains_key(source)) {
            // The device that says it can be the one that is about to be removed.
            let Some(one_less) = left.checked_sub(1) else {
                return;
            };
            *left = one_less;
        }
        let rather = self.rather;
        let all = self.all.entry(what.to_owned()).or_default();
        let known = all.get_mut(source);
        let is_new = known
            .as_deref()
            .is_none_or(|known| order(rather, source, known) < order(rather, source, &one));
        let was_on = known
            .as_deref()
            .is_some_and(|known| known.since.on || known.was_on);
        if !is_new {
            if let Some(known) = known {
                known.was_on |= one.since.on && !known.since.on;
                // If one of those on the way is removed, it would be gone otherwise, though the one who says it has
                // heard it from somebody else since, or from the user.
                if known.since == one.since {
                    known.came_by(one.by);
                }
            }
            return;
        }
        all.insert(source.to_owned(), Heard { was_on, ..one });
        while all.len() > MOST_SOURCES {
            let others = all.iter().filter(|(by, _)| *by != HERE);
            let oldest = others.min_by_key(|(by, one)| order(rather, by, one));
            let Some(oldest) = oldest.map(|(by, _)| by.clone()) else {
                return;
            };
            all.remove(&oldest);
        }
    }

    /// The clock was ahead by days when the user said something here. The other devices wouldn't take that, and this
    /// one wouldn't take what they say later.
    pub(crate) fn settle_clock(&mut self, now: u64) {
        let here = self.all.values_mut().filter_map(|all| all.get_mut(HERE));
        for one in here.filter(|one| one.since.at > now.saturating_add(AHEAD)) {
            one.since.at = now;
        }
    }

    /// The account has this, signed.
    pub(crate) fn see(&mut self, signed: &List, now: u64) {
        let mut left = self.left(ACCOUNT, false);
        for (what, since) in signed {
            // Also if another device has said the same, which counts more.
            let by = vec![(ACCOUNT.to_owned(), now)];
            let one = Heard {
                since: *since,
                by,
                was_on: false,
                ways: Vec::new(),
            };
            self.take(what, ACCOUNT, one, now, &mut left);
        }
    }

    /// Another device of this user says this. It may not have heard of a removal yet, and pass on what it shouldn't.
    pub(crate) fn hear(
        &mut self,
        by: &str,
        said: &List,
        hearsay: &Hearsay,
        doubts: &Doubts,
        now: u64,
    ) {
        let first_hand = said.iter().map(|(what, since)| {
            let one = Heard {
                since: *since,
                by: Vec::new(),
                was_on: false,
                ways: Vec::new(),
            };
            (what, one)
        });
        // If there are too many, rather what is on.
        let (on, off): (Vec<_>, Vec<_>) = hearsay.iter().partition(|(_, one)| one.since.on);
        let hearsay = on.into_iter().chain(off);
        let hearsay = hearsay.map(|(what, one)| (what, one.clone()));
        let (mut itself, mut from_others) = (self.left(by, false), self.left(by, true));
        for (what, mut one) in first_hand.chain(hearsay.filter(|(_, one)| one.fits())) {
            one.by.push((by.to_owned(), now));
            if !one.is_doubtful(doubts) {
                let left = match one.by.len() {
                    1 => &mut itself,
                    _ => &mut from_others,
                };
                self.take(what, by, one, now, left);
            }
        }
    }

    /// What somebody who has a removed device could have said goes, on whatever way it came. Returns what was on, now
    /// or before one of them said otherwise, and has nobody left who says so.
    pub(crate) fn doubt(&mut self, doubts: &Doubts, now: u64) -> Vec<String> {
        let was_on =
            |all: &BTreeMap<String, Heard>| all.values().any(|one| one.since.on || one.was_on);
        let before = self.list(now).into_keys();
        let before: Vec<_> = before.filter(|what| was_on(&self.all[what])).collect();
        for all in self.all.values_mut() {
            all.retain(|_, one| one.without_doubtful(doubts));
        }
        self.all.retain(|_, all| !all.is_empty());
        let mut gone = before;
        gone.retain(|what| !self.all.contains_key(what));
        gone
    }

    /// The user has just removed a device from here, and goes by what is here now. The others hear it from this one,
    /// whoever said it first.
    pub(crate) fn confirm(&mut self, now: u64) {
        for (what, since) in self.list(now) {
            // That something is off which was never on is nobody's word. The removed one can have made up thousands.
            let was_on = self.all[&what]
                .values()
                .any(|one| one.since.on || one.was_on);
            if since.on || was_on {
                self.set(&what, since);
            }
        }
    }

    pub(crate) fn knows(&self) -> BTreeSet<&str> {
        self.all.keys().map(String::as_str).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000_000;

    fn out(who: &str, at: u64) -> Doubts {
        Doubts {
            out: BTreeMap::from([(who.to_owned(), at)]),
            clear: ["phone", "laptop", "new itskey", "lost"]
                .map(str::to_owned)
                .into(),
        }
    }

    fn tells(from: &Book, name: &str, to: &mut Book, now: u64) {
        let (list, hearsay) = from.to_tell(now);
        to.hear(name, &list, &hearsay, &Doubts::default(), now);
    }

    #[test]
    fn what_was_said_last_counts_in_whatever_order_it_comes() {
        let new = || Book::new(true, 100);
        let mut phone = new();
        phone.say("ann", true, NOW, NOW);
        let mut laptop = new();
        tells(&phone, "phone", &mut laptop, NOW + 1);
        laptop.say("ann", false, NOW + 2, NOW + 2);
        laptop.say("ben", true, NOW + 3, NOW + 3);
        phone.say("ann", true, NOW + 4, NOW + 4);
        assert_eq!(phone.list(NOW + 5)["ann"].at, NOW, "nothing new was said");
        tells(&laptop, "laptop", &mut phone, NOW + 5);
        tells(&phone, "phone", &mut laptop, NOW + 6);
        assert_eq!(phone.list(NOW + 7), laptop.list(NOW + 7));
        assert!(phone.is("ben", NOW + 7) && !phone.is("ann", NOW + 7));
        // That nothing was ever set is no word.
        let mut none = new();
        none.say("ann", false, NOW, NOW);
        assert_eq!(none, new());
    }

    /// The phone heard it from a device that was removed then, and says it itself since. The server swaps the two.
    #[test]
    fn what_the_user_confirmed_stays_whichever_word_comes_first() {
        let on = Since { on: true, at: NOW };
        let through = |who: &[&str]| {
            let by = who.iter().map(|who| ((*who).to_owned(), NOW + 5));
            let heard = Heard {
                since: on,
                by: by.collect(),
                was_on: false,
                ways: Vec::new(),
            };
            Hearsay::from([("eve".to_owned(), heard)])
        };
        let passed_on = through(&["lost itskey"]);
        let itself = List::from([("eve".to_owned(), on)]);
        let doubts = out("lost", NOW);
        for is_first in [true, false] {
            let mut laptop = Book::new(true, 10);
            laptop.hear(
                "phone",
                &List::new(),
                &passed_on,
                &Doubts::default(),
                NOW + 5,
            );
            if is_first {
                laptop.hear(
                    "phone",
                    &itself,
                    &Hearsay::new(),
                    &Doubts::default(),
                    NOW + 6,
                );
            }
            laptop.doubt(&doubts, NOW + 7);
            if !is_first {
                laptop.hear("phone", &itself, &Hearsay::new(), &doubts, NOW + 8);
            }
            assert!(laptop.is("eve", NOW + 9), "{is_first}");

            // The same if it came to the phone from the others, on a longer way.
            let other = through(&["tablet itskey", "pc itskey"]);
            let clear = ["tablet itskey", "pc itskey", "phone"].map(ToOwned::to_owned);
            let doubts = Doubts {
                clear: clear.into(),
                ..doubts.clone()
            };
            let both = match is_first {
                true => [&passed_on, &other],
                false => [&other, &passed_on],
            };
            let mut laptop = Book::new(true, 10);
            for one in both {
                laptop.hear("phone", &List::new(), one, &Doubts::default(), NOW + 5);
            }
            laptop.hear("phone", &List::new(), both[0], &Doubts::default(), NOW + 6);
            assert_eq!(laptop.all["eve"]["phone"].ways.len(), 1);
            assert!(laptop.to_tell(NOW + 6).1["eve"].ways.is_empty());
            laptop.doubt(&doubts, NOW + 7);
            assert!(laptop.is("eve", NOW + 9), "{is_first}");
        }
    }

    /// Whoever makes a device picks its name, and this one sounds like one that was removed and is known.
    #[test]
    fn a_device_isnt_another_one_because_its_name_begins_the_same() {
        let doubts = out("lost", NOW);
        assert!(doubts.is_about("lost itskey", NOW) && doubts.is_about("lost x itskey", NOW));
        assert_eq!(crate::devices::id_in("lost x itskey"), "lost x");
        assert!(!doubts.is_about("new itskey", NOW));
    }

    /// An old tablet of the user's, in somebody else's hands.
    #[test]
    fn a_device_that_names_thousands_doesnt_keep_the_others_out() {
        let off = Since { on: false, at: NOW };
        let on = Since { on: true, at: NOW };
        let junk: List = (0..20).map(|one| (format!("junk{one:02}"), off)).collect();
        let heard = |since, by: &[&str]| Heard {
            since,
            by: by.iter().map(|by| ((*by).to_owned(), NOW)).collect(),
            was_on: false,
            ways: Vec::new(),
        };
        let hearsay: Hearsay = (0..20)
            .map(|one| (format!("heard{one:02}"), heard(off, &["laptop"])))
            .collect();
        let doubts = Doubts::default();
        let mut phone = Book::new(true, 10);
        phone.hear("tablet", &junk, &hearsay, &doubts, NOW);
        assert_eq!(phone.list(NOW).len(), 20);
        phone.say("ann", true, NOW, NOW);
        // The phone passes that on, and the laptop takes what the user said there all the same.
        phone.confirm(NOW);
        let mut laptop = Book::new(true, 10);
        laptop.hear("tablet", &junk, &hearsay, &doubts, NOW);
        tells(&phone, "phone", &mut laptop, NOW);
        assert!(laptop.is("ann", NOW));
        laptop.hear(
            "phone",
            &List::from([("ben".to_owned(), on)]),
            &Hearsay::new(),
            &doubts,
            NOW,
        );
        assert!(laptop.is("ben", NOW));
        // What somebody took back stays so, also if only the removed one had said both.
        let mut new = Book::new(true, 10);
        for (since, at) in [(on, NOW), (Since { at: NOW + 1, ..off }, NOW + 1)] {
            let said = List::from([("carol".to_owned(), since)]);
            new.hear("old", &said, &Hearsay::new(), &doubts, at);
        }
        new.confirm(NOW + 2);
        assert_eq!(new.to_tell(NOW + 2).0["carol"].at, NOW + 1);
        // Names that no message could carry on.
        let long = "x".repeat(400);
        assert!(!heard(on, &[&long, &long, &long, &long]).fits());
        assert!(!heard(on, &["a\u{1}b"]).fits() && heard(on, &["phone", "laptop"]).fits());
    }

    #[test]
    fn nothing_counts_from_days_to_come() {
        let for_ever = |on| List::from([("ann".to_owned(), Since { on, at: u64::MAX })]);
        let mut book = Book::new(true, 100);
        book.see(&for_ever(true), NOW);
        book.hear(
            "tablet",
            &for_ever(true),
            &Hearsay::new(),
            &Doubts::default(),
            NOW,
        );
        assert_eq!(book, Book::new(true, 100));
        // The clock here was ahead by days when the user said it.
        book.say("ann", true, 50 * NOW, 50 * NOW);
        assert!(book.is("ann", NOW));
        book.settle_clock(NOW);
        assert_eq!(book.list(NOW)["ann"].at, NOW);
        book.say("ann", false, NOW + 1, NOW + 1);
        assert!(!book.is("ann", NOW + 2));
    }

    #[test]
    fn a_clock_that_is_behind_doesnt_undo_what_the_user_says_now() {
        let mut book = Book::new(true, 100);
        book.say("ann", true, NOW, NOW);
        book.say("ann", false, NOW - 200, NOW - 200);
        assert!(!book.is("ann", NOW));
        assert_eq!(book.list(NOW)["ann"].at, NOW + 1);
    }

    /// The phone removes the tablet. The server keeps that from the laptop, while whoever has the tablet says that
    /// Ann isn't blocked and Ben is.
    #[test]
    fn what_a_removed_device_says_goes_with_the_news_of_it() {
        for in_the_account in [false, true] {
            let mut phone = Book::new(true, 100);
            phone.say("ann", true, NOW, NOW);
            let mut laptop = Book::new(true, 100);
            tells(&phone, "phone", &mut laptop, NOW + 1);
            let gone_at = NOW + 1000;

            let mut tablet = Book::new(true, 100);
            tablet.say("ann", true, NOW, NOW);
            tablet.say("ann", false, NOW + 2000, NOW + 2000);
            tablet.say("ben", true, NOW + 2000, NOW + 2000);
            let said = tablet.list(NOW + 2000);
            if in_the_account {
                laptop.see(&said, NOW + 3000);
            } else {
                laptop.hear(
                    "tablet itskey",
                    &said,
                    &Hearsay::new(),
                    &Doubts::default(),
                    NOW + 3000,
                );
                // It can also say that it heard it from the phone long ago.
                let since = said["ben"];
                let by = vec![("phone".to_owned(), NOW)];
                let was_on = false;
                let carol = Heard {
                    since,
                    by,
                    was_on,
                    ways: Vec::new(),
                };
                let hearsay = Hearsay::from([("carol".to_owned(), carol)]);
                laptop.hear(
                    "tablet itskey",
                    &List::new(),
                    &hearsay,
                    &Doubts::default(),
                    NOW + 3000,
                );
            }
            assert!(!laptop.is("ann", NOW + 3000) && laptop.is("ben", NOW + 3000));

            // The phone hears it from the laptop, and knows of the removal.
            let doubts = out("tablet", gone_at);
            let before = phone.clone();
            let (list, hearsay) = laptop.to_tell(NOW + 4000);
            phone.hear("laptop", &list, &hearsay, &doubts, NOW + 4000);
            assert_eq!(phone, before);
            // Ben was blocked by nobody else, so the user is asked.
            let unclear = laptop.doubt(&doubts, NOW + 5000);
            assert_eq!(unclear.contains(&"carol".to_owned()), !in_the_account);
            assert!(unclear.contains(&"ben".to_owned()));
            assert_eq!(laptop.list(NOW + 5000), phone.list(NOW + 5000));
        }
    }

    /// Whoever has the tablet approves another device with it, and that one says it.
    #[test]
    fn a_device_that_nobody_knows_has_no_say_either() {
        let mut laptop = Book::new(true, 100);
        laptop.say("ann", true, NOW, NOW);
        let off = Since {
            on: false,
            at: NOW + 50,
        };
        let said = List::from([("ann".to_owned(), off)]);
        laptop.hear(
            "new itskey",
            &said,
            &Hearsay::new(),
            &Doubts::default(),
            NOW + 60,
        );
        assert!(!laptop.is("ann", NOW + 70));
        let mut doubts = out("tablet", NOW + 40);
        laptop.doubt(&doubts, NOW + 70);
        assert!(!laptop.is("ann", NOW + 70));
        doubts.clear.remove("new itskey");
        laptop.doubt(&doubts, NOW + 70);
        assert!(laptop.is("ann", NOW + 70));
    }

    /// The phone is lost. The new one has the list from the account, or from the laptop that has it from there. A
    /// tablet that hears of it only later doesn't know the exact time.
    #[test]
    fn what_was_said_before_the_removal_stays() {
        let mut lost = Book::new(true, 100);
        lost.say("ann", true, NOW, NOW);
        let mut laptop = Book::new(true, 100);
        laptop.see(&lost.list(NOW), NOW + 10);
        let mut new = Book::new(true, 100);
        tells(&laptop, "laptop", &mut new, NOW + 20);
        assert!(new.doubt(&out("lost", NOW + 30), NOW + 30).is_empty());
        new.confirm(NOW + 30);
        let doubts = out("lost", NOW - 1000);
        assert_eq!(laptop.doubt(&doubts, NOW + 40), ["ann"]);
        let mut tablet = Book::new(true, 100);
        let (list, hearsay) = new.to_tell(NOW + 40);
        for one in [&mut laptop, &mut tablet] {
            one.hear("new itskey", &list, &hearsay, &doubts, NOW + 50);
            assert!(one.is("ann", NOW + 60));
            assert_eq!(one.list(NOW + 60), new.list(NOW + 60));
        }
    }

    mod order {
        use super::super::{BTreeMap, Book, Doubts, Heard, Hearsay, List, Since};
        use crate::dice::Dice;

        const CASES: usize = 3_000;
        const NOW: u64 = 1_000;

        fn since(dice: &mut Dice) -> Since {
            Since {
                on: dice.roll(2) == 0,
                at: 1 + dice.roll(5),
            }
        }

        fn hears(book: &mut Book, by: &str, said: &List) {
            match by {
                "account" => book.see(said, NOW),
                _ => book.hear(by, said, &Hearsay::new(), &Doubts::default(), NOW),
            }
        }

        /// From two devices and from the account, each word as often as it likes.
        #[test]
        fn what_was_said_last_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0011);
            for case in 0..CASES {
                let rather = dice.roll(2) == 0;
                let some = 2 + dice.roll(6);
                let all: Vec<_> = (0..some)
                    .map(|_| {
                        let by = dice.one_of(&["phone", "tablet", "account"]);
                        let mut said = List::new();
                        for _ in 0..1 + dice.roll(2) {
                            let what = dice.one_of(&["ann", "ben", "eve"]).to_owned();
                            said.insert(what, since(&mut dice));
                        }
                        (by, said)
                    })
                    .collect();
                let mut list = || {
                    let mut book = Book::new(rather, 100);
                    for (by, said) in dice.shuffled(&all) {
                        hears(&mut book, by, &said);
                    }
                    book.list(NOW)
                };
                assert_eq!(list(), list(), "{case}: {rather} {all:?}");
            }
        }

        /// The user says something here and there, and the devices tell each other, with some of it lost. Once all of them
        /// have said all that they know, they know the same.
        #[test]
        fn devices_that_go_on_telling_each_other_agree() {
            let mut dice = Dice(0x51ce_0012);
            let names = ["laptop", "phone", "tablet"];
            for case in 0..CASES {
                let rather = dice.roll(2) == 0;
                let mut books = [(); 3].map(|()| Book::new(rather, 100));
                let tell = |books: &mut [Book; 3], from: usize, to: usize| {
                    let (list, hearsay) = books[from].to_tell(NOW);
                    books[to].hear(names[from], &list, &hearsay, &Doubts::default(), NOW);
                };
                for _ in 0..3 + dice.roll(8) {
                    let here = dice.roll(3) as usize;
                    if dice.roll(2) == 0 {
                        let (what, on) = (dice.one_of(&["ann", "ben"]), dice.roll(2) == 0);
                        let at = 1 + dice.roll(5);
                        books[here].say(what, on, at, at);
                    } else {
                        let to = (here + 1 + dice.roll(2) as usize) % 3;
                        tell(&mut books, here, to);
                    }
                }
                let pairs = [(0, 1), (0, 2), (1, 0), (1, 2), (2, 0), (2, 1)];
                for _ in 0..3 {
                    for (from, to) in dice.shuffled(&pairs) {
                        tell(&mut books, from, to);
                    }
                }
                let lists = books.each_ref().map(|book| book.list(NOW));
                assert!(
                    lists[0] == lists[1] && lists[1] == lists[2],
                    "{case}: {lists:?}"
                );
            }
        }

        /// The same word of the phone, which has it from others on more ways than are kept.
        #[test]
        fn on_which_ways_a_word_came_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0013);
            let on = Since { on: true, at: 5 };
            for case in 0..CASES {
                let some = 2 + dice.roll(6);
                let all: Vec<_> = (0..some)
                    .map(|_| {
                        let long = 1 + dice.roll(3);
                        let way = (0..long).map(|_| dice.one_of(&["pc", "tablet", "watch"]));
                        way.map(|who| (who.to_owned(), 7)).collect::<Vec<_>>()
                    })
                    .collect();
                let mut ways = || {
                    let mut book = Book::new(true, 100);
                    for by in dice.shuffled(&all) {
                        let heard = Heard {
                            since: on,
                            by,
                            ways: Vec::new(),
                            was_on: false,
                        };
                        let hearsay = Hearsay::from([("eve".to_owned(), heard)]);
                        let doubts = Doubts::default();
                        book.hear("phone", &List::new(), &hearsay, &doubts, NOW);
                    }
                    let heard = book.all["eve"]["phone"].clone();
                    (heard.by, heard.ways)
                };
                assert_eq!(ways(), ways(), "{case}: {all:?}");
            }
        }

        /// The user blocked Eve on the phone. Whoever has their lost device told the phone that she isn't blocked, and the
        /// phone passed that on. Then the laptop hears that the device was removed. Or it knew that before.
        #[test]
        fn what_a_removed_device_took_back_through_another_one_is_asked_about() {
            let eve = || "eve".to_owned();
            let itself = List::from([(eve(), Since { on: true, at: 5 })]);
            let passed_on = Heard {
                since: Since { on: false, at: 7 },
                by: vec![("lost itskey".to_owned(), 25)],
                ways: Vec::new(),
                was_on: false,
            };
            let passed_on = Hearsay::from([(eve(), passed_on)]);
            let doubts = Doubts {
                out: BTreeMap::from([("lost".to_owned(), 20)]),
                clear: ["phone".to_owned()].into(),
            };
            let hears = |knows_it_before: bool| {
                let mut laptop = Book::new(true, 100);
                let then = match knows_it_before {
                    true => doubts.clone(),
                    false => Doubts::default(),
                };
                laptop.hear("phone", &itself, &Hearsay::new(), &then, 30);
                laptop.hear("phone", &List::new(), &passed_on, &then, 31);
                let asked = laptop.doubt(&doubts, 32);
                (laptop.list(NOW), asked)
            };
            let (right, _) = hears(true);
            assert!(right["eve"].on);
            let (list, asked) = hears(false);
            assert!(
                list == right || asked.contains(&eve()),
                "{list:?} {asked:?}"
            );
        }
    }
}
