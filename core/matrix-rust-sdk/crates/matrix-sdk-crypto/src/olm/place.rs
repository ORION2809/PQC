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

/// Whether a change belongs to this message, going by what its sender says inside
/// the encryption. It does if one of the two says nothing: it's from an older
/// version then, or wasn't encrypted.
pub fn is_meant_for<T, U>(change: &Raw<T>, message: &Raw<U>) -> bool {
    belongs_to(change).is_none_or(|names| is_one_of(message, &names))
}

/// Whether this message has one of these names. An own message that went out more
/// than once has several. One without any was stored by an older version.
pub fn is_one_of<T>(message: &Raw<T>, names: &[String]) -> bool {
    let place = message.get_field::<String>(PLACE).ok().flatten();
    let places = message.get_field::<Vec<String>>(PLACES).ok().flatten();
    let mut all = place.into_iter().chain(places.into_iter().flatten()).peekable();
    all.peek().is_none() || all.any(|place| names.contains(&place))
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
    }
    // Of each session the last one. So the answer doesn't depend on the order.
    let mut last: Vec<Change> = Vec::new();
    for (at, change) in changes.into_iter().enumerate() {
        let place = change.get_field::<String>(PLACE).ok().flatten();
        let place = place.and_then(|place| {
            let (session, index) = place.rsplit_once(':')?;
            Some((session.to_owned(), index.parse().ok()?))
        });
        let written = change.get_field(WRITTEN).ok().flatten();
        let written = written.unwrap_or_else(|| {
            let there = change.get_field::<u64>("origin_server_ts").ok().flatten();
            there.unwrap_or(0).min(MilliSecondsSinceUnixEpoch::now().get().into())
        });
        let change = Change { at, place, written };
        let same = change.place.as_ref().and_then(|(session, _)| {
            last.iter_mut().find(|one| one.place.as_ref().is_some_and(|(id, _)| id == session))
        });
        match same {
            Some(known) if known.place < change.place => *known = change,
            Some(_) => (),
            None => last.push(change),
        }
    }
    last.into_iter().max_by_key(|one| (one.written, one.at)).map(|one| one.at)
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

    use super::{BELONGS_TO, PLACE, PLACES, Raw, WRITTEN, is_meant_for, newest_of};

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

        // From an older version, or not encrypted.
        let old = || Raw::new(&json!({})).unwrap().cast_unchecked::<Value>();
        assert_eq!(newest_of([&old(), &old()]), Some(1));
        assert_eq!(newest_of([&first, &old()]), Some(0));
        assert_eq!(newest_of::<Value>([]), None);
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
