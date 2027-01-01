// Copyright 2026 The PQC app contributors
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Not part of the upstream SDK: a name for a message that the server can't
//! give to another one.
//!
//! The server hands out the event IDs. It can give the same message different
//! ones for different people, and then what one of them says about it, like a
//! reaction or a change, belongs to another message for the others. The session
//! and the index in it are the same for everyone who can open the message.

use ruma::{MilliSecondsSinceUnixEpoch, serde::Raw};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use vodozemac::megolm::MegolmMessage;

/// Where the name is in a decrypted event. Nothing that was encrypted gets
/// there.
pub const PLACE: &str = "io.github.orion2809.place";
/// Where the sender says, inside the encryption, which message this one belongs
/// to. More than one if it went out more than once.
pub const BELONGS_TO: &str = "io.github.orion2809.belongs_to";

/// The same in what this device keeps of an own message that went out more than
/// once: nobody knows which one the others got.
pub const PLACES: &str = "io.github.orion2809.places";

/// Where a device says, inside the encryption, which message it sent before this
/// one. A server that leaves that one out can be told by it. More than one name
/// if that one went out more than once: the server chooses which one the others
/// get, and it can bring that about by failing the first time.
pub const AFTER: &str = "io.github.orion2809.after";
/// Where a device says, inside the encryption, when it wrote this, in
/// milliseconds since 1970 by the server's clock. The server could pass it on
/// hours later, as the answer to something else.
pub const WRITTEN: &str = "io.github.orion2809.written";
/// Where a device that opened this notes, next to [`PLACE`], that its sender made
/// another message with the same name. Somebody else may have only that one.
/// Nothing that was encrypted gets there.
pub const NOT_THE_ONLY_ONE: &str = "io.github.orion2809.not_the_only_one";
/// Clocks can be wrong, but not by more in honest hands for long.
const TWO_DAYS: u64 = 2 * 24 * 60 * 60 * 1000;

/// Inside an encrypted reply or reaction: a fingerprint of the message that it's
/// about, with the salt of that message. The answer can be there for longer than
/// the message, and people can have it who came after the message. A code of four
/// digits, or a "Yes", they'd find by trying all of them.
const ANSWERS_WHOLE: &str = "io.github.orion2809.answers.whole";
/// The same from earlier versions, without all that is shown.
const ANSWERS_SALTED: &str = "io.github.orion2809.answers.salted";
/// And for a message without a salt.
const ANSWERS: &str = "io.github.orion2809.answers";
/// Inside every encrypted message: something random, which goes with it.
pub const SALT: &str = "io.github.orion2809.salt";

/// What a reply or a reaction says about the message that it's about: who wrote it
/// and what it says, before any edit. And under which name.
///
/// Whoever doesn't have a message gets it from the server, and the server could
/// pick another one. And an app of somebody's own making can encrypt two messages
/// for the same place in a session. If the server gives one of them to one person
/// and the other one to another, they have the same name, see [`PLACE`], and only
/// this differs.
pub fn fingerprint<T>(message: &Raw<T>) -> Option<(&'static str, String)> {
    let mut names = [ANSWERS_WHOLE, ANSWERS].into_iter();
    names.find_map(|name| Some((name, fingerprint_as(name, message)?)))
}

fn fingerprint_as<T>(name: &str, message: &Raw<T>) -> Option<String> {
    use serde_json::Value;

    let sender = message.get_field::<Value>("sender").ok()??;
    let content = message.get_field::<Value>("content").ok()??;
    let kind = content["msgtype"].as_str()?;
    let hash = |file: &Value| file["hashes"]["sha256"].clone();
    let mut message = vec![sender, kind.into(), content["body"].clone(), hash(&content["file"])];
    if name != ANSWERS {
        message.push(content[SALT].as_str()?.into());
    }
    if name == ANSWERS_WHOLE {
        // With another key the same file is another one. And a "Yes" can answer another question.
        let small = &content["info"]["thumbnail_file"];
        message.extend([hash(small), content["filename"].clone()]);
        message.extend([&content["file"], small].map(|file| file["key"]["k"].clone()));
        message.extend([&content["file"], small].map(|file| file["iv"].clone()));
        message.extend([ANSWERS_WHOLE, ANSWERS_SALTED, ANSWERS].map(|name| content[name].clone()));
    }
    let print = Sha256::digest(Value::from(message).to_string());
    // As earlier versions wrote it.
    Some(format!("{}=", vodozemac::base64_encode(print)))
}

/// What this reply or reaction says about the message that it's about. Earlier
/// versions say nothing.
pub fn answers<T>(event: &Raw<T>) -> Vec<(&'static str, String)> {
    let content = event.get_field::<serde_json::Value>("content").ok().flatten();
    let content = content.unwrap_or_default();
    let names = [ANSWERS_WHOLE, ANSWERS_SALTED, ANSWERS].into_iter();
    // Something odd fits no message.
    let print = |told: &serde_json::Value| told.as_str().unwrap_or_default().to_owned();
    names.filter_map(|name| Some((name, print(content.get(name)?)))).collect()
}

/// Whether all of that is said of this message.
pub fn is_about<T>(answers: &[(&'static str, String)], message: &Raw<T>) -> bool {
    answers.iter().all(|(name, told)| fingerprint_as(name, message).as_ref() == Some(told))
}

/// Whether a change belongs to this message, going by what its sender says inside
/// the encryption. It does if one of the two says nothing: it's from an older
/// version then, or wasn't encrypted.
pub fn is_meant_for<T, U>(change: &Raw<T>, message: &Raw<U>) -> bool {
    belongs_to(change).is_none_or(|names| is_one_of(message, &names))
}

/// Whether this message has one of these names. An own message that went out more
/// than once has several. One without any was stored by an older version.
pub fn is_one_of<T>(message: &Raw<T>, names: &[String]) -> bool {
    let all = names_of(message);
    all.is_empty() || all.iter().any(|place| names.contains(place))
}

/// The names of a decrypted message, see [`PLACE`] and [`PLACES`].
pub fn names_of<T>(message: &Raw<T>) -> Vec<String> {
    let place = message.get_field::<String>(PLACE).ok().flatten();
    let places = message.get_field::<Vec<String>>(PLACES).ok().flatten();
    place.into_iter().chain(places.into_iter().flatten()).collect()
}

/// The message that an event belongs to, as its sender says. If that one went
/// out more than once, any of its names.
pub fn belongs_to<T>(event: &Raw<T>) -> Option<Vec<String>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Names {
        One(String),
        Any(Vec<String>),
    }
    let mut content = event.get_field::<serde_json::Value>("content").ok()??;
    match serde_json::from_value(content.get_mut(BELONGS_TO)?.take()) {
        Ok(Names::One(name)) => Some(vec![name]),
        Ok(Names::Any(names)) => Some(names),
        // Whoever says something else says that it belongs to nothing here.
        Err(_) => Some(Vec::new()),
    }
}

/// Which of these changes of a message its sender made last. They're given in the
/// order of the chat, and that is the server's word: it can pass on an older one
/// after a newer one, and then what somebody took back would stand there as their
/// last word.
///
/// Within a session the index says it. Between two sessions it's the time that
/// was written inside the encryption. An older app, or one that isn't sure of
/// its clock, wrote none, and then it's the server's time. The order only decides
/// if nothing else does.
pub fn newest_of<'a, T: 'a>(changes: impl IntoIterator<Item = &'a Raw<T>>) -> Option<usize> {
    struct Change {
        at: usize,
        place: Option<(String, u32)>,
        written: u64,
        says: String,
    }
    // Of each session the last one. So the answer doesn't depend on the order.
    let mut last: Vec<Change> = Vec::new();
    for (at, change) in changes.into_iter().enumerate() {
        let place = change.get_field::<String>(PLACE).ok().flatten();
        let place = place.and_then(|place| {
            let (session, index) = place.rsplit_once(':')?;
            Some((session.to_owned(), index.parse().ok()?))
        });
        // Whoever has a stolen device could write from the year 3000, and nothing that
        // its owner corrects would ever show. It's held to the server's time and not to
        // the one on this device's clock: the answer would be another one the day after
        // tomorrow, with nothing new in the chat.
        let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());
        let there = change.get_field::<u64>("origin_server_ts").ok().flatten();
        let latest = there.unwrap_or(now).saturating_add(TWO_DAYS);
        let written = change.get_field::<u64>(WRITTEN).ok().flatten();
        let written = written.filter(|written| *written <= latest);
        let written = written.unwrap_or_else(|| {
            there.unwrap_or(0).min(now)
        });
        let says = change.get_field::<serde_json::Value>("content").ok().flatten();
        let says = says.map(|says| says.to_string()).unwrap_or_default();
        let change = Change { at, place, written, says };
        let same = change.place.as_ref().and_then(|(session, _)| {
            last.iter_mut().find(|one| one.place.as_ref().is_some_and(|(id, _)| id == session))
        });
        // Two that somebody made for the same place: the same one for everybody,
        // wherever the server puts them.
        match same {
            Some(known) if (&known.place, &known.says) < (&change.place, &change.says) => {
                *known = change
            }
            Some(_) => (),
            None => last.push(change),
        }
    }
    // Two from the same moment: the same one for everybody. Only without a name it's the order.
    let last = last.into_iter().map(|one| {
        let named = one.place.map(|place| (place, one.says));
        ((one.written, named, one.at), one.at)
    });
    last.max_by(|one, other| one.0.cmp(&other.0)).map(|(_, at)| at)
}

/// The name of a message that was encrypted just now.
pub fn place_of<T>(content: &Raw<T>) -> Option<String> {
    #[derive(Deserialize)]
    struct Content {
        session_id: String,
        ciphertext: String,
    }
    let Content { session_id, ciphertext } = content.deserialize_as_unchecked().ok()?;
    let index = MegolmMessage::from_base64(&ciphertext).ok()?.message_index();
    Some(format!("{session_id}:{index}"))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        BELONGS_TO, PLACE, PLACES, Raw, SALT, WRITTEN, answers, fingerprint, is_about,
        is_meant_for, newest_of,
    };

    fn change(place: &str, written: u64) -> Raw<Value> {
        Raw::new(&json!({ PLACE: place, WRITTEN: written })).unwrap().cast_unchecked()
    }

    #[test]
    fn the_server_doesnt_pick_the_last_change() {
        let (first, second, third) = (change("a:1", 100), change("a:2", 90), change("b:0", 200));
        // Within a session the clock says nothing, whatever the server told about the time.
        assert_eq!(newest_of([&first, &second]), Some(1));
        assert_eq!(newest_of([&second, &first]), Some(0));
        for (all, newest) in [
            ([&first, &second, &third], 2),
            ([&third, &first, &second], 0),
            ([&second, &third, &first], 1),
        ] {
            assert_eq!(newest_of(all), Some(newest));
        }
        // Two sessions, and the older one has the highest index.
        assert_eq!(newest_of([&change("b:0", 200), &change("a:9", 100)]), Some(0));
        // Then an older app changed it once more, and the server says when.
        let older = |there: u64| {
            let event = json!({ PLACE: "c:0", "origin_server_ts": there });
            Raw::new(&event).unwrap()
        };
        assert_eq!(newest_of([&older(300), &change("b:0", 200)]), Some(0));
        assert_eq!(newest_of([&change("b:0", 200), &older(100)]), Some(0));

        // Whoever has somebody's device says something from the year 3000.
        let now = u64::from(super::MilliSecondsSinceUnixEpoch::now().get());
        assert_eq!(newest_of([&change("a:0", u64::MAX), &change("b:0", now)]), Some(1));

        // Of the same moment.
        assert_eq!(newest_of([&change("a:1", 7), &change("b:1", 7)]), Some(1));
        assert_eq!(newest_of([&change("b:1", 7), &change("a:1", 7)]), Some(0));

        // Two with one name.
        let says = |words: &str| {
            let change = json!({ PLACE: "a:4", "content": { "body": words } });
            Raw::new(&change).unwrap().cast_unchecked::<Value>()
        };
        assert_eq!(newest_of([&says("No"), &says("Yes")]), Some(1));
        assert_eq!(newest_of([&says("Yes"), &says("No")]), Some(0));

        // Nor does what somebody writes from in three days win once these are over.
        let change = |place: &str, written: u64, there: u64| {
            let change = json!({ PLACE: place, WRITTEN: written, "origin_server_ts": there });
            Raw::new(&change).unwrap().cast_unchecked::<Value>()
        };
        let long_ago = now - 9 * super::TWO_DAYS;
        let ahead = change("a:0", long_ago + 2 * super::TWO_DAYS, long_ago);
        assert_eq!(newest_of([&ahead, &change("b:0", long_ago + 60_000, long_ago + 1)]), Some(1));

        // From an older version, or not encrypted.
        let old = || Raw::new(&json!({})).unwrap().cast_unchecked::<Value>();
        assert_eq!(newest_of([&old(), &old()]), Some(1));
        assert_eq!(newest_of([&first, &old()]), Some(0));
        assert_eq!(newest_of::<Value>([]), None);
    }

    #[test]
    fn a_reaction_is_about_the_words_that_its_sender_saw() {
        let message = |body: &str, salt: Value| {
            let content = json!({ "msgtype": "m.text", "body": body, SALT: salt });
            Raw::new(&json!({ "sender": "@m:x", "content": content, PLACE: "a:1" })).unwrap()
        };
        let reaction = |to: &Raw<Value>| {
            let (name, print) = fingerprint(to).unwrap();
            answers(&Raw::new(&json!({ "content": { name: print } })).unwrap())
        };
        let salts = [["1", "2"], ["1", "1"]].map(|both| both.map(|salt| json!(salt)));
        for [one, two] in salts.into_iter().chain([[json!(null), json!(null)]]) {
            let (lunch, money) = (message("Lunch at noon?", one.clone()), message("Pay Eve?", two));
            assert!(is_about(&reaction(&lunch), &lunch));
            assert!(!is_about(&reaction(&lunch), &money));
            // Leaving out the salt doesn't help.
            let bare = message("Pay Eve?", json!(null));
            assert!(one.is_null() || !is_about(&reaction(&lunch), &bare));
        }
        // Nor does it to show another small picture, or to answer another question.
        let whole = |more: Value| {
            let mut content = json!({ "msgtype": "m.image", "body": "Yes", SALT: "1" });
            content.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            Raw::new(&json!({ "sender": "@m:x", "content": content })).unwrap()
        };
        let plain = reaction(&whole(json!({})));
        assert!(is_about(&plain, &whole(json!({ "m.mentions": {} }))));
        for more in [
            json!({ "info": { "thumbnail_file": { "hashes": { "sha256": "a" } } } }),
            json!({ "file": { "key": { "k": "a" } } }),
            json!({ "filename": "a" }),
            json!({ "io.github.orion2809.answers.whole": "a" }),
        ] {
            assert!(!is_about(&plain, &whole(more)));
        }
        // From an older version.
        assert!(is_about(&[], &message("Lunch at noon?", json!(null))));
        let odd = Raw::new(&json!({ "content": { "io.github.orion2809.answers": {} } })).unwrap();
        assert!(!is_about(&answers(&odd), &message("Lunch at noon?", json!("1"))));
    }

    #[test]
    fn a_change_belongs_to_what_its_sender_says() {
        let message = |place: Option<&str>| Raw::new(&json!({ PLACE: place })).unwrap();
        let change = |to: Value| Raw::new(&json!({ "content": { BELONGS_TO: to } })).unwrap();
        for (to, belongs) in [
            (json!("a:1"), true),
            (json!("a:2"), false),
            (json!(["a:0", "a:1"]), true),
            (json!(["a:0"]), false),
            (json!({}), false),
        ] {
            assert_eq!(is_meant_for(&change(to), &message(Some("a:1"))), belongs);
        }
        let nothing = Raw::new(&json!({ "content": {} })).unwrap();
        assert!(is_meant_for(&nothing, &message(Some("a:1"))));
        assert!(is_meant_for(&change(json!("a:1")), &message(None)));
        // An own message that went out twice.
        let twice = Raw::new(&json!({ PLACES: ["a:1", "a:2"] })).unwrap();
        assert!(is_meant_for(&change(json!("a:2")), &twice));
        assert!(!is_meant_for(&change(json!("a:3")), &twice));
    }
}
