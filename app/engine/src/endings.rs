//! The list of what is going to disappear, in the encrypted store.
//!
//! Whoever writes a lot with a long time makes it long on every device in the chat. So it's kept in
//! parts, and only those are written in which something changed. As one piece, two thousand messages
//! cost over half a megabyte of writing for each one after them.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use matrix_sdk::{
    Client,
    ruma::{EventId, OwnedEventId, OwnedRoomId, RoomId},
};

use crate::disappearing::Ending;

/// The whole list as earlier versions kept it, and the first half of the name of each part.
const STORE_KEY: &str = "nacre.disappearing";

/// Two chats can have an event of the same ID, if the server wants it.
pub(crate) type Which = (OwnedRoomId, OwnedEventId);
type List = BTreeMap<Which, Ending>;

/// How a list is written. Each of them says itself in which chat it is.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Written {
    All(Vec<(OwnedEventId, Ending)>),
    /// By earlier versions.
    Once(BTreeMap<OwnedEventId, Ending>),
}

fn read_list(saved: &[u8]) -> Option<List> {
    let all = match serde_json::from_slice(saved).ok()? {
        Written::All(all) => all,
        Written::Once(all) => all.into_iter().collect(),
    };
    let all = all.into_iter();
    Some(
        all.map(|(id, ending)| ((ending.room.clone(), id), ending))
            .collect(),
    )
}

fn to_write(list: &List) -> Vec<u8> {
    let all: Vec<_> = list.iter().map(|((_, id), ending)| (id, ending)).collect();
    serde_json::to_vec(&all).unwrap_or_default()
}

#[derive(Default)]
pub(crate) struct Kept {
    parts: BTreeMap<u8, List>,
    unsaved: BTreeSet<u8>,
    /// These can't be read right now. What comes new into them is only in memory until the app starts again.
    unread: BTreeSet<u8>,
}

/// The same for the same event, in every version of the app.
fn part_of(id: &EventId) -> u8 {
    let sum = |sum: u32, byte: &u8| (sum ^ u32::from(*byte)).wrapping_mul(16_777_619);
    (id.as_bytes().iter().fold(2_166_136_261, sum) >> 24) as u8
}

fn name_of(part: u8) -> Vec<u8> {
    format!("{STORE_KEY}/{part}").into_bytes()
}

impl Kept {
    pub(crate) async fn load(client: &Client) -> Self {
        let read = async |name: &[u8]| {
            let mut saved = client.state_store().get_custom_value(name).await;
            // Whoever took this for an empty part would write over it.
            for _ in 0..20 {
                let Err(error) = &saved else { break };
                tracing::warn!("What disappears couldn't be read: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                saved = client.state_store().get_custom_value(name).await;
            }
            let saved = saved.map_err(drop)?;
            Ok::<_, ()>(saved.and_then(|saved| read_list(&saved)))
        };
        let mut kept = Self::default();
        for part in 0..=u8::MAX {
            match read(&name_of(part)).await {
                Ok(Some(list)) => drop(kept.parts.insert(part, list)),
                Ok(None) => (),
                Err(()) => drop(kept.unread.insert(part)),
            }
        }
        if let Ok(Some(earlier)) = read(STORE_KEY.as_bytes()).await {
            for ((_, id), ending) in earlier {
                kept.insert(id, ending);
            }
            if kept.save(client).await {
                let _ = client
                    .state_store()
                    .remove_custom_value(STORE_KEY.as_bytes())
                    .await;
            }
        }
        kept
    }

    /// Write what changed. Whatever couldn't be written is tried again the next time.
    pub(crate) async fn save(&mut self, client: &Client) -> bool {
        // Each one stays in there until it's written: the app can be locked in the middle of this.
        for part in self.unsaved.clone() {
            if self.unread.contains(&part) {
                continue;
            }
            let store = client.state_store();
            let written = match self.parts.get(&part).filter(|list| !list.is_empty()) {
                Some(list) => {
                    let list = to_write(list);
                    store.set_custom_value(&name_of(part), list).await
                }
                None => store.remove_custom_value(&name_of(part)).await,
            };
            if let Err(error) = written {
                tracing::error!("What disappears couldn't be saved: {error}");
            } else {
                self.unsaved.remove(&part);
            }
        }
        self.unsaved.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Which, &Ending)> {
        self.parts.values().flatten()
    }

    pub(crate) fn get(&self, room: &RoomId, id: &EventId) -> Option<&Ending> {
        let list = self.parts.get(&part_of(id))?;
        list.get(&(room.to_owned(), id.to_owned()))
    }

    pub(crate) fn insert(&mut self, id: OwnedEventId, ending: Ending) {
        let part = part_of(&id);
        self.parts
            .entry(part)
            .or_default()
            .insert((ending.room.clone(), id), ending);
        self.unsaved.insert(part);
    }

    pub(crate) fn remove(&mut self, room: &RoomId, id: &EventId) {
        let part = part_of(id);
        let list = self.parts.get_mut(&part);
        if list
            .and_then(|list| list.remove(&(room.to_owned(), id.to_owned())))
            .is_some()
        {
            self.unsaved.insert(part);
        }
    }

    pub(crate) fn retain(&mut self, stays: impl Fn(&Ending) -> bool) {
        for (part, list) in &mut self.parts {
            let before = list.len();
            list.retain(|_, ending| stays(ending));
            if list.len() != before {
                self.unsaved.insert(*part);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{event_id, room_id};
    use serde_json::json;

    use super::*;

    #[test]
    fn an_event_stays_in_its_part() {
        let part = |id: &str| part_of(&EventId::parse(id).unwrap());
        // Another version of the app has to find them again.
        assert_eq!(part("$a"), 88);
        assert_eq!(part("$a"), part("$a"));
        let parts: BTreeSet<_> = (0..4000).map(|n| part(&format!("$message{n}"))).collect();
        assert!(parts.len() > 250, "they're spread out: {}", parts.len());
    }

    /// The server gives messages of two chats the same ID.
    #[test]
    fn the_end_of_one_message_isnt_the_end_of_another() {
        let ending = |room: &str, at| -> Ending {
            serde_json::from_value(json!({ "room": room, "at": at, "own": false })).unwrap()
        };
        let [here, there] = [room_id!("!here:x"), room_id!("!there:x")];
        let id = event_id!("$same");
        let mut kept = Kept::default();
        kept.insert(id.to_owned(), ending("!here:x", 1));
        assert!(kept.get(there, id).is_none());
        kept.insert(id.to_owned(), ending("!there:x", 2));
        let list = &kept.parts[&part_of(id)];
        assert_eq!(list.len(), 2);
        let read = read_list(&to_write(list)).unwrap();
        assert!(read.keys().eq(list.keys()));
        kept.remove(there, id);
        assert!(kept.get(here, id).is_some());

        let earlier = json!({ "$same": { "room": "!here:x", "at": 1, "own": false } });
        let read = read_list(earlier.to_string().as_bytes()).unwrap();
        assert!(read.contains_key(&(here.to_owned(), id.to_owned())));
    }
}
