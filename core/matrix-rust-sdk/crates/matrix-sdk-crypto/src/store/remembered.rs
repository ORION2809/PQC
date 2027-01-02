// Copyright 2026 The Matrix.org Foundation C.I.C.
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

//! What the post-quantum mode remembers about Megolm sessions beyond the
//! sessions themselves: which message came as which event, and everyone who
//! vouched for a session.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

use ruma::{
    DeviceId, DeviceKeyAlgorithm, EventId, MilliSecondsSinceUnixEpoch, OwnedRoomId, RoomId,
    TransactionId, UserId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;
use vodozemac::{Curve25519PublicKey, base64_encode};

use super::{Result, Store};
use crate::{
    olm::{FromBackup, InboundGroupSession, PickledInboundGroupSession, SenderData},
    types::{SigningKeys, deserialize_curve_key, serialize_curve_key},
};

/// How many messages of a session are remembered in one place.
const MESSAGES_PER_ENTRY: u32 = 128;
/// One byte for the message's place, the start of the hash of its event ID, and
/// the start of the hash of what is encrypted in it.
const RECORD_SIZE: usize = 1 + HASH + HASH;
const HASH: usize = 16;
/// As earlier versions wrote it, without the last one.
const SHORT_RECORD_SIZE: usize = 1 + HASH;
/// What stands there in its place: nobody knows it any more.
const UNKNOWN: [u8; HASH] = [0; HASH];
/// So many messages with one name are known. Honest devices make one.
const WITH_ONE_NAME: usize = 4;
/// Of a message that nobody took for days, only so many of the last tries are known.
const TRIES: usize = 16;
/// Set in the first byte until the message is in the chat. It was opened, but
/// what became of it isn't known yet.
const NOT_IN_CHAT: u8 = 1 << 7;
const _: () = assert!(MESSAGES_PER_ENTRY <= NOT_IN_CHAT as u32);

/// A key in the store that doesn't say what it is about.
fn key(purpose: &str, parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("{purpose}:{}", base64_encode(hash.finalize()))
}

/// Whether a record is about the message at this place.
fn is_of(record: &[u8], place: u8) -> bool {
    record[0] & !NOT_IN_CHAT == place
}

/// What became of a message that was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Came {
    /// It's new, or came as this event before.
    AsThis,
    /// The same one came as another event.
    AsAnother,
    /// Its sender made another one for the same place in the session.
    NotTheOnlyOne,
}

fn owner_key(room_id: &RoomId, session_id: &str, owner: &UserId) -> String {
    let parts = [room_id.as_bytes(), session_id.as_bytes(), owner.as_bytes()];
    key("megolm-session-owner", &parts)
}

/// The names of the copies that [`Store::remember_other_owner`] made.
fn copies_key(room_id: &RoomId, session_id: &str) -> String {
    key("megolm-session-copies", &[room_id.as_bytes(), session_id.as_bytes()])
}

const DOUBTED_BACKUPS: &str = "io.github.orion2809.doubted_backups";

/// Who sent a room key, see [`Store::senders_of`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SenderOf {
    room_id: OwnedRoomId,
    session_id: String,
    #[serde(deserialize_with = "deserialize_curve_key", serialize_with = "serialize_curve_key")]
    sender_key: Curve25519PublicKey,
    signing_keys: SigningKeys<DeviceKeyAlgorithm>,
    sender_data: SenderData,
}

/// In place of the name of a backup's key.
fn source_of(who: &DeviceId) -> String {
    format!("device {who}")
}

/// By the names of their keys.
type DoubtedBackups = BTreeMap<String, MilliSecondsSinceUnixEpoch>;

impl Store {
    /// Remember which event a message came as.
    ///
    /// An honest device encrypts one message at each index of a session. The
    /// event ID is the server's word, so without this the server could show
    /// one message several times.
    ///
    /// Somebody with an app of their own can encrypt two messages at one index.
    /// Whichever came first would be the only one here, and for somebody else,
    /// or a new device, that's the other one. So neither is left out, and the
    /// second one says it. `encrypted` is what only its sender could make: not
    /// the signatures, which they could make again for the same message.
    ///
    /// Someone else who sends a copy under their own name doesn't count,
    /// otherwise they could keep the original from being shown.
    pub(crate) async fn is_first_event_of_message(
        &self,
        room_id: &RoomId,
        session_id: &str,
        message_index: u32,
        sender: &UserId,
        event_id: &EventId,
        encrypted: &[u8],
    ) -> Result<Came> {
        let entry = (message_index / MESSAGES_PER_ENTRY).to_be_bytes();
        let parts = [room_id.as_bytes(), session_id.as_bytes(), sender.as_bytes(), &entry];
        let place = (message_index % MESSAGES_PER_ENTRY) as u8;
        let (event, encrypted) =
            (Sha256::digest(event_id.as_bytes()), Sha256::digest(encrypted));
        let (event, encrypted) = (&event[..HASH], &encrypted[..HASH]);

        // Two copies may be decrypted at the same time.
        let _guard = self.inner.remembered_messages_lock.lock().await;
        let mut records = self.messages_at(&parts).await?;

        let known: Vec<_> = records
            .chunks_exact(RECORD_SIZE)
            .filter(|record| is_of(record, place))
            .map(|record| record[1..].split_at(HASH))
            .collect();
        let came = if known.is_empty() { Came::AsThis } else { Came::NotTheOnlyOne };
        if let Some(at) = known.iter().position(|known| known.0 == event) {
            // The server gave its name to another one.
            let is_other = known[at].1 != encrypted && known[at].1 != UNKNOWN;
            // The first one knew of no other.
            return Ok(if at == 0 && !is_other { Came::AsThis } else { Came::NotTheOnlyOne });
        }
        if known.iter().any(|known| known.1 == encrypted || known.1 == UNKNOWN) {
            return Ok(Came::AsAnother);
        }
        // Not kept any more, but not left out either: nobody would hear of it.
        if known.len() >= WITH_ONE_NAME {
            return Ok(Came::NotTheOnlyOne);
        }

        records.push(place | NOT_IN_CHAT);
        records.extend_from_slice(event);
        records.extend_from_slice(encrypted);
        self.set_custom_value(&key("megolm-messages-2", &parts), records).await?;

        Ok(came)
    }

    /// The records of one entry, also as an earlier version left them.
    async fn messages_at(&self, parts: &[&[u8]]) -> Result<Vec<u8>> {
        if let Some(records) = self.get_custom_value(&key("megolm-messages-2", parts)).await? {
            return Ok(records);
        }
        let short = self.get_custom_value(&key("megolm-messages", parts)).await?;
        let short = short.unwrap_or_default();
        Ok(short.chunks_exact(SHORT_RECORD_SIZE).flat_map(|one| [one, &UNKNOWN].concat()).collect())
    }

    /// These messages are in the chat now.
    ///
    /// Opening one isn't enough for that. The server can pass on a new message
    /// under the ID of an old one, or wrap it into another. Then nobody gets to
    /// see it.
    pub(crate) async fn note_in_chat(
        &self,
        room_id: &RoomId,
        messages: impl IntoIterator<Item = (&str, u32, &UserId)>,
    ) -> Result<()> {
        let mut places = BTreeMap::<(&str, &UserId, [u8; 4]), Vec<u8>>::new();
        for (session_id, message_index, sender) in messages {
            let entry = (message_index / MESSAGES_PER_ENTRY).to_be_bytes();
            let places = places.entry((session_id, sender, entry)).or_default();
            places.push((message_index % MESSAGES_PER_ENTRY) as u8);
        }

        let _guard = self.inner.remembered_messages_lock.lock().await;
        for ((session_id, sender, entry), places) in places {
            let parts = [room_id.as_bytes(), session_id.as_bytes(), sender.as_bytes(), &entry];
            let mut records = self.messages_at(&parts).await?;
            let mut is_new = false;
            for record in records.chunks_exact_mut(RECORD_SIZE) {
                if record[0] & NOT_IN_CHAT != 0 && places.contains(&(record[0] & !NOT_IN_CHAT)) {
                    record[0] &= !NOT_IN_CHAT;
                    is_new = true;
                }
            }
            if is_new {
                self.set_custom_value(&key("megolm-messages-2", &parts), records).await?;
            }
        }
        Ok(())
    }

    /// Whether a message was in the chat before, as whatever event.
    pub(crate) async fn came_before(
        &self,
        room_id: &RoomId,
        session_id: &str,
        message_index: u32,
        sender: &UserId,
    ) -> Result<bool> {
        let entry = (message_index / MESSAGES_PER_ENTRY).to_be_bytes();
        let parts = [room_id.as_bytes(), session_id.as_bytes(), sender.as_bytes(), &entry];
        let place = (message_index % MESSAGES_PER_ENTRY) as u8;
        let records = self.messages_at(&parts).await?;

        Ok(records.chunks_exact(RECORD_SIZE).any(|record| record[0] == place))
    }

    /// The name of the last message that this device sent to a room and that the
    /// server took. All its names if it went out more than once.
    pub(crate) async fn last_sent(&self, room_id: &RoomId) -> Result<Vec<String>> {
        let saved = self.get_custom_value(&key("last-sent", &[room_id.as_bytes()])).await?;
        let saved = saved.and_then(|saved| String::from_utf8(saved).ok()).unwrap_or_default();
        Ok(saved.split_whitespace().map(ToOwned::to_owned).collect())
    }

    /// Note that a message is about to go out under this name. Returns the names
    /// of all tries so far, this one included.
    pub(crate) async fn note_try(
        &self,
        room_id: &RoomId,
        transaction_id: &TransactionId,
        place: &str,
    ) -> Result<Vec<String>> {
        /// Of so many messages it's known how often they went out.
        const MESSAGES: usize = 64;

        let key = key("last-tried", &[room_id.as_bytes()]);
        let name = base64_encode(&Sha256::digest(transaction_id.as_bytes())[..12]);
        let saved = self.get_custom_value(&key).await?;
        let mut tried: Vec<(String, Vec<String>)> =
            saved.and_then(|saved| serde_json::from_slice(&saved).ok()).unwrap_or_default();
        let mut places = match tried.iter().position(|(one, _)| *one == name) {
            Some(known) => tried.remove(known).1,
            None => Vec::new(),
        };
        places.push(place.to_owned());
        tried.push((name, first_and_last(&places, TRIES)));
        let old = tried.len().saturating_sub(MESSAGES);
        self.set_custom_value(&key, serde_json::to_vec(&tried[old..])?).await?;
        Ok(tried.pop().map(|(_, places)| places).unwrap_or_default())
    }

    pub(crate) async fn set_last_sent(&self, room_id: &RoomId, places: &[String]) -> Result<()> {
        if places.is_empty() {
            return Ok(());
        }
        // If the server refused it often enough before it took it, nobody would ever hear
        // of this message otherwise.
        let names = first_and_last(places, TRIES - 1);
        let key = key("last-sent", &[room_id.as_bytes()]);
        self.set_custom_value(&key, names.join(" ").into_bytes()).await
    }

    /// The room is deleted here. Whoever knows it could see by these that this
    /// device wrote there.
    pub(crate) async fn forget_last_sent(&self, room_id: &RoomId) -> Result<()> {
        for purpose in ["last-sent", "last-tried"] {
            self.remove_custom_value(&key(purpose, &[room_id.as_bytes()])).await?;
        }
        Ok(())
    }

    /// Remember that someone else also sent us the key of a session that we have.
    ///
    /// Everyone who can read a session can also pass its key on as their own,
    /// and nothing in the key says whose it is. So neither may stand in the
    /// other's way: the messages of each are held to what we know about the
    /// device that gave us the key in their name.
    ///
    /// Returns `false` if it is the same user, or if we don't know who sent the
    /// new one.
    pub(super) async fn remember_other_owner(
        &self,
        known: &InboundGroupSession,
        new: &InboundGroupSession,
    ) -> Result<bool> {
        let Some(new_owner) = new.sender_data.user_id() else { return Ok(false) };
        let known_owner = known.sender_data.user_id();
        if known_owner.as_ref() == Some(&new_owner) {
            return Ok(false);
        }

        for (session, owner) in [(known, known_owner), (new, Some(new_owner))] {
            let Some(owner) = owner else { continue };

            let is_better = match self.session_from_owner(session, &owner).await? {
                Some(before) => {
                    match session.sender_data.compare_trust_level(&before.sender_data) {
                        Ordering::Greater => true,
                        Ordering::Equal => session.first_known_index() < before.first_known_index(),
                        Ordering::Less => false,
                    }
                }
                None => true,
            };
            if is_better {
                let pickle = serde_json::to_vec(&session.pickle().await)?;
                let key = owner_key(session.room_id(), session.session_id(), &owner);
                self.note_copy(session.room_id(), session.session_id(), &key).await?;
                self.set_custom_value(&key, pickle).await?;
            }
        }

        Ok(true)
    }

    /// The given session as we got it from the given user, if they and somebody
    /// else sent us its key.
    pub(crate) async fn session_from_owner(
        &self,
        session: &InboundGroupSession,
        owner: &UserId,
    ) -> Result<Option<InboundGroupSession>> {
        let key = owner_key(session.room_id(), session.session_id(), owner);
        let Some(pickle) = self.get_custom_value(&key).await? else { return Ok(None) };
        let pickle: PickledInboundGroupSession = serde_json::from_slice(&pickle)?;
        let mut session = InboundGroupSession::from_pickle(pickle)?;
        let since = match session.from_backup() {
            Some(from) => self.doubted_backups().await?.get(&from.key).copied(),
            None => None,
        };
        if since.is_some_and(|since| session.from_backup().is_some_and(|from| from.at >= since)) {
            session.doubt_sender();
        }

        Ok(Some(session))
    }

    /// The room keys that don't say who sent them, or that could say what they
    /// like about it, see [`Self::import_from_doubted_backup`].
    pub async fn sessions_without_sender(&self) -> Result<Vec<(OwnedRoomId, String)>> {
        let sessions = self.get_inbound_group_sessions_without_sender().await?;
        let doubted = sessions.iter().filter(|session| session.is_doubted());
        Ok(doubted.map(|one| (one.room_id().to_owned(), one.session_id().to_owned())).collect())
    }

    /// Who sent these, for another device of this user. Only of those that came
    /// here from the sender, and that nobody else has passed on as theirs.
    pub async fn senders_of(&self, sessions: &[(OwnedRoomId, String)]) -> Result<Vec<SenderOf>> {
        let mut known = Vec::new();
        for (room_id, session_id) in sessions {
            let Some(session) = self.get_inbound_group_session(room_id, session_id).await? else {
                continue;
            };
            let is_first_hand = !session.has_been_imported()
                && session.from_backup().is_none()
                && session.forwarder_data.is_none()
                && !session.sender_data.should_recalculate();
            if is_first_hand && self.copies(&copies_key(room_id, session_id)).await?.is_empty() {
                known.push(SenderOf {
                    room_id: room_id.clone(),
                    session_id: session_id.clone(),
                    sender_key: session.creator_info.curve25519_key,
                    signing_keys: (*session.creator_info.signing_keys).clone(),
                    sender_data: session.sender_data.clone(),
                });
            }
        }

        Ok(known)
    }

    /// Another device of this user, `who`, says who sent these. The messages
    /// are signed with the key that a session is called by, so there's nothing
    /// else to be unsure of. Returns how many of them nobody knew here.
    ///
    /// To take that back see [`Self::doubt_senders_from_device`].
    pub async fn take_senders_from(&self, who: &DeviceId, all: Vec<SenderOf>) -> Result<usize> {
        let from = FromBackup { key: source_of(who), at: MilliSecondsSinceUnixEpoch::now() };
        let mut sessions = Vec::new();
        for one in all {
            let session = self.get_inbound_group_session(&one.room_id, &one.session_id).await?;
            let Some(mut session) = session.filter(InboundGroupSession::is_doubted) else {
                continue;
            };
            let is_the_same = session.creator_info.curve25519_key == one.sender_key
                && *session.creator_info.signing_keys == one.signing_keys;
            if !is_the_same || one.sender_data.should_recalculate() {
                warn!(session_id = one.session_id, "A room key here isn't the one that was sent");
                continue;
            }
            session.sender_data = one.sender_data;
            session.came_from_backup(from.clone());
            sessions.push(session);
        }
        let many = sessions.len();
        // What is open already hears of it that way.
        self.crypto_store().save_inbound_group_sessions(sessions, None).await?;

        Ok(many)
    }

    /// That device was in other hands since then.
    pub async fn doubt_senders_from_device(
        &self,
        who: &DeviceId,
        since: MilliSecondsSinceUnixEpoch,
    ) -> Result<usize> {
        self.doubt_senders_from_backup(&source_of(who), since).await
    }

    /// The backups that somebody else could write to, and since when. See
    /// [`Self::doubt_senders_from_backup`].
    async fn doubted_backups(&self) -> Result<DoubtedBackups> {
        let saved = self.get_custom_value(DOUBTED_BACKUPS).await?;
        Ok(saved.map(|saved| serde_json::from_slice(&saved)).transpose()?.unwrap_or_default())
    }

    /// The same for one that is called that.
    pub async fn doubted_backup_since(
        &self,
        name: &str,
    ) -> Result<Option<MilliSecondsSinceUnixEpoch>> {
        Ok(self.doubted_backups().await?.get(name).copied())
    }

    pub(super) async fn note_doubted_backup(
        &self,
        name: &str,
        since: MilliSecondsSinceUnixEpoch,
    ) -> Result<()> {
        let mut all = self.doubted_backups().await?;
        let known = all.entry(name.to_owned()).or_insert(since);
        *known = since.min(*known);
        self.set_custom_value(DOUBTED_BACKUPS, serde_json::to_vec(&all)?).await
    }

    /// The copies of a session have to go with it.
    async fn note_copy(&self, room_id: &RoomId, session_id: &str, copy: &str) -> Result<()> {
        let key = copies_key(room_id, session_id);
        let mut all = self.copies(&key).await?;
        if all.insert(copy.to_owned()) {
            self.set_custom_value(&key, serde_json::to_vec(&all)?).await?;
        }
        Ok(())
    }

    async fn copies(&self, key: &str) -> Result<BTreeSet<String>> {
        let saved = self.get_custom_value(key).await?;
        Ok(saved.map(|saved| serde_json::from_slice(&saved)).transpose()?.unwrap_or_default())
    }

    /// Forget what others have passed on as theirs of this session. Its key
    /// opens the same messages.
    pub(crate) async fn forget_copies(&self, room_id: &RoomId, session_id: &str) -> Result<()> {
        let key = copies_key(room_id, session_id);
        for copy in self.copies(&key).await? {
            self.remove_custom_value(&copy).await?;
        }
        self.remove_custom_value(&key).await
    }
}

/// Of too many tries the first one and the newest. The server took one of these: the
/// newest, or the first one, if only its answer got lost.
fn first_and_last(places: &[String], most: usize) -> Vec<String> {
    if places.len() <= most {
        return places.to_vec();
    }
    let newest = &places[places.len() + 1 - most..];
    places[..1].iter().chain(newest).cloned().collect()
}
