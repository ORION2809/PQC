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

//! Olm messages from devices that we can't judge yet.
//!
//! The server gives each of them to us only once, and often before it has shown
//! us the sender's device with its certificate. So such a message stays closed
//! in the store. It's opened as soon as the sender's identity vouches for the
//! device, before all later messages.

use std::{collections::BTreeMap, time::Duration};

use matrix_sdk_common::{deserialized_responses::ProcessedToDeviceEvent, sleep::sleep};
use ruma::{
    MilliSecondsSinceUnixEpoch, OwnedUserId, UserId, api::client::sync::sync_events::DeviceLists,
    events::AnyToDeviceEvent, serde::Raw, time::Instant,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, warn};
use vodozemac::Curve25519PublicKey;

use super::{EncryptionSyncChanges, OlmMachine};
use crate::{
    DecryptionSettings,
    error::OlmResult,
    identities::certificate,
    store::{Result as StoreResult, StoreTransaction, caches::StoreCache},
    types::events::room::encrypted::{EncryptedToDeviceEvent, ToDeviceEncryptedEventContent},
    verification::{is_clock_right, latest_now},
};

/// Where they are in the store.
const MESSAGES: &str = "messages-from-unknown-devices";

/// The server can send as many messages in anyone's name as it likes. So there
/// is a limit for one person, where the oldest ones go, and one for all, where
/// they go for whoever has the most.
const MESSAGES_PER_USER: usize = 100;
const MESSAGES_IN_ALL: usize = 1000;
/// The same in bytes. All of them are written down anew with each one that comes.
const BYTES_PER_USER: usize = 1280 * 1024;
const BYTES_IN_ALL: usize = 4 * 1024 * 1024;
/// A room key takes about a quarter of this. Only our own devices have more to say.
const LONGEST: usize = 32 * 1024;
/// For as long as a server keeps messages.
const DAYS: u64 = 30;

/// Whether this one waits as well.
///
/// Somebody who shares no chat with us can have invited us, weeks ago, and has a key for each day
/// since then. Of those the first ones wait and later ones don't push them out, so that nobody
/// keeps us writing.
fn take_in(rest: &mut Vec<WaitingMessage>, mut message: WaitingMessage) -> bool {
    let of_sender = |other: &WaitingMessage| other.sender == message.sender;
    let theirs = rest.iter().filter(|other| of_sender(other));
    let mut count = theirs.clone().count();
    let mut bytes = message.len() + theirs.clone().map(WaitingMessage::len).sum::<usize>();
    // Asking for the first one's device made us look after them.
    let is_stranger = message.from_a_stranger || theirs.clone().any(|other| other.from_a_stranger);
    if is_stranger && (count >= MESSAGES_PER_USER || bytes > BYTES_PER_USER) {
        warn!(sender = ?message.sender, "A stranger sends too many messages");
        return false;
    }
    while count >= MESSAGES_PER_USER || bytes > BYTES_PER_USER {
        let Some(oldest) = rest.iter().position(of_sender) else { break };
        bytes -= rest.remove(oldest).len();
        count -= 1;
    }
    message.from_a_stranger = is_stranger;
    rest.push(message);
    true
}

/// Many names with many messages each don't push out the few of someone else.
fn make_room(rest: &mut Vec<WaitingMessage>) {
    let mut bytes: usize = rest.iter().map(WaitingMessage::len).sum();
    if rest.len() <= MESSAGES_IN_ALL && bytes <= BYTES_IN_ALL {
        return;
    }
    warn!("Too many messages from unknown devices");

    // The sizes of each person's messages, the oldest last.
    let mut sizes = BTreeMap::<OwnedUserId, Vec<usize>>::new();
    for message in rest.iter().rev() {
        sizes.entry(message.sender.clone()).or_default().push(message.len());
    }
    let mut left = rest.len();
    let mut going = BTreeMap::<OwnedUserId, usize>::new();
    while left > MESSAGES_IN_ALL || bytes > BYTES_IN_ALL {
        let by_number = left > MESSAGES_IN_ALL;
        let much =
            |sizes: &Vec<usize>| if by_number { sizes.len() } else { sizes.iter().sum::<usize>() };
        let Some((user, sizes)) = sizes.iter_mut().max_by_key(|(_, sizes)| much(sizes)) else {
            break;
        };
        bytes -= sizes.pop().unwrap_or(0);
        left -= 1;
        *going.entry(user.clone()).or_default() += 1;
    }
    rest.retain(|message| match going.get_mut(&message.sender) {
        Some(more) if *more > 0 => {
            *more -= 1;
            false
        }
        _ => true,
    });
}

/// When somebody's devices were looked up because of messages from one that we
/// don't know.
///
/// Each of these messages could name another one that doesn't exist, and all
/// devices of a person can have megabytes. So after a few times it's done once
/// in a while only, and then also for what came in between.
#[derive(Debug, Default)]
pub(super) struct Asked(BTreeMap<OwnedUserId, Times>);

#[derive(Debug)]
struct Times {
    since: Instant,
    often: u8,
    again: bool,
}

impl Asked {
    const AT_ONCE: u8 = 3;
    const PAUSE: Duration = Duration::from_secs(10 * 60);

    fn may_ask(&mut self, user: &UserId) -> bool {
        // Whoever makes up names doesn't fill the memory.
        if self.0.len() >= 1000 {
            self.0.retain(|_, times| times.since.elapsed() < Self::PAUSE);
        }
        let now = || Times { since: Instant::now(), often: 0, again: false };
        let times = self.0.entry(user.to_owned()).or_insert_with(now);
        if times.since.elapsed() >= Self::PAUSE {
            *times = now();
        }
        times.again = times.often >= Self::AT_ONCE;
        times.often = times.often.saturating_add(1);
        !times.again
    }

    fn whose_turn_it_is(&mut self) -> Vec<OwnedUserId> {
        let waits = |times: &Times| times.again && times.since.elapsed() >= Self::PAUSE;
        let users = self.0.iter().filter(|(_, times)| waits(times)).map(|(user, _)| user.clone());
        let users: Vec<_> = users.collect();
        for user in &users {
            self.0.remove(user);
        }
        users
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct WaitingMessage {
    sender: OwnedUserId,
    sender_key: Curve25519PublicKey,
    since: MilliSecondsSinceUnixEpoch,
    event: Raw<AnyToDeviceEvent>,
    /// We had nothing to do with its sender when it came.
    #[serde(default)]
    from_a_stranger: bool,
}

impl WaitingMessage {
    fn len(&self) -> usize {
        self.event.json().get().len()
    }

    fn is_too_old(&self) -> bool {
        // A clock that jumps ahead for a moment would throw all of them away, and
        // they come only once.
        if !is_clock_right() {
            return false;
        }
        let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());
        // Far ahead it's from when the server said so for a moment, and would never end.
        now.abs_diff(self.since.get().into()) > DAYS * 24 * 60 * 60 * 1000
    }
}

/// The messages that waited when the server's next answer came.
#[derive(Default)]
pub(super) struct Waiting {
    /// These can be opened now.
    pub(super) ready: Vec<WaitingMessage>,
    pub(super) rest: Vec<WaitingMessage>,
}

impl Waiting {
    pub(super) fn events(&self) -> impl Iterator<Item = Raw<AnyToDeviceEvent>> {
        self.ready.iter().map(|message| message.event.clone())
    }
}

impl OlmMachine {
    /// Open the messages that waited for the sender's device, if there are any
    /// that can be opened by now. To be called after each answer to a
    /// `/keys/query`.
    ///
    /// The result is like the one of [`OlmMachine::receive_sync_changes`].
    pub async fn receive_waiting_messages(
        &self,
        decryption_settings: &DecryptionSettings,
    ) -> OlmResult<Vec<ProcessedToDeviceEvent>> {
        if self.waiting_messages().await?.ready.is_empty() {
            return Ok(vec![]);
        }

        // They go the same way as those that come with a sync.
        let nothing = EncryptionSyncChanges {
            to_device_events: vec![],
            changed_devices: &DeviceLists::new(),
            one_time_keys_counts: &Default::default(),
            unused_fallback_keys: None,
            next_batch_token: None,
        };
        let (events, _) =
            self.receive_sync_changes_impl(nothing, decryption_settings, false).await?;

        Ok(events)
    }

    pub(super) async fn waiting_messages(&self) -> StoreResult<Waiting> {
        let mut waiting = Waiting::default();

        for message in self.stored_messages().await? {
            if message.is_too_old() {
                debug!(sender = ?message.sender, "A message waited too long for its device");
            } else if self.is_approved(&message.sender, message.sender_key).await? {
                waiting.ready.push(message);
            } else {
                waiting.rest.push(message);
            }
        }

        Ok(waiting)
    }

    async fn stored_messages(&self) -> StoreResult<Vec<WaitingMessage>> {
        Ok(match self.store().get_custom_value(MESSAGES).await? {
            // An error here would keep every answer of the server from being received.
            Some(value) => serde_json::from_slice(&value).unwrap_or_else(|error| {
                error!(?error, "The messages that wait for a device can't be read");
                vec![]
            }),
            None => vec![],
        })
    }

    /// Keep the message for later, if we can't judge its sender's device yet.
    /// Returns `true` if so.
    pub(super) async fn has_to_wait(
        &self,
        cache: &StoreCache,
        event: &EncryptedToDeviceEvent,
        raw_event: &Raw<AnyToDeviceEvent>,
    ) -> bool {
        let ToDeviceEncryptedEventContent::OlmV3Curve25519MlKemAesSha2(content) = &event.content
        else {
            return false;
        };
        if !certificate::required() {
            return false;
        }

        match self.is_approved(&event.sender, content.sender_key).await {
            Ok(true) => return false,
            Ok(false) => {}
            Err(error) => error!(?error, "Couldn't look up the device that sent a message"),
        }

        let is_own = event.sender == *self.user_id();
        if raw_event.json().get().len() > LONGEST && !is_own {
            warn!(sender = ?event.sender, "A message is too long to wait for its sender's device");
            return true;
        }

        debug!(sender = ?event.sender, "A message has to wait for its sender's device");
        let from_a_stranger = !is_own && !self.is_tracked(cache, &event.sender).await;
        self.inner.new_waiting_messages.lock().await.push(WaitingMessage {
            sender: event.sender.clone(),
            sender_key: content.sender_key,
            since: latest_now(),
            event: raw_event.clone(),
            from_a_stranger,
        });

        if is_own || self.inner.asked_for_senders.lock().await.may_ask(&event.sender) {
            self.look_up(cache, &event.sender).await;
        }

        true
    }

    async fn look_up(&self, cache: &StoreCache, user: &UserId) {
        let key_query_manager = &self.inner.identity_manager.key_query_manager;
        let asked = async {
            key_query_manager.synced(cache).await?.mark_user_as_changed(user).await
        };
        if let Err(error) = asked.await {
            error!(?error, "Couldn't mark the sender of a message for a query");
        }
    }

    /// Those whose turn came meanwhile, see [`Asked`].
    pub(super) async fn look_up_senders_later(&self, transaction: &StoreTransaction) {
        let users = self.inner.asked_for_senders.lock().await.whose_turn_it_is();
        for user in users {
            self.look_up(transaction.cache(), &user).await;
        }
    }

    async fn is_tracked(&self, cache: &StoreCache, user: &UserId) -> bool {
        let key_query_manager = &self.inner.identity_manager.key_query_manager;
        let synced = key_query_manager.synced(cache).await;
        synced.is_ok_and(|synced| synced.tracked_users().contains(user))
    }

    /// Does the owner's identity vouch for the device with this key?
    async fn is_approved(
        &self,
        user: &UserId,
        curve25519: Curve25519PublicKey,
    ) -> StoreResult<bool> {
        let device = self.store().get_device_from_curve_key(user, curve25519).await?;

        Ok(device.is_some_and(|device| device.is_cross_signed_by_owner() || device.is_verified()))
    }

    /// Store the messages that came just now and have to wait. This has to
    /// happen before the server is told that we have them.
    ///
    /// The ones that were opened stay for now. They go when what was in them is
    /// stored. If the app is closed in between, they can't be opened again, and
    /// that does no harm.
    pub(super) async fn store_new_waiting_messages(&self, waiting: &mut Waiting) {
        let new = std::mem::take(&mut *self.inner.new_waiting_messages.lock().await);
        if new.is_empty() {
            return;
        }

        let mut is_any_new = false;
        for message in new {
            let rest = &mut waiting.rest;
            is_any_new |= take_in(rest, message);
            // Not each time, but before counting takes long.
            if rest.len() >= 2 * MESSAGES_IN_ALL {
                make_room(rest);
            }
        }
        if !is_any_new {
            return;
        }
        make_room(&mut waiting.rest);

        let all: Vec<_> = waiting.ready.iter().chain(&waiting.rest).collect();
        // Like what was received, see `save_what_was_received`.
        let mut wait = Duration::from_millis(250);
        while let Err(error) = self.save_waiting_messages(&all).await {
            error!(?error, "Messages that have to wait couldn't be saved, trying again");
            sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(10));
        }
    }

    /// What was in the opened messages is stored, so they can go.
    pub(super) async fn forget_opened_messages(&self, waiting: Waiting) {
        if !waiting.ready.is_empty()
            && let Err(error) = self.save_waiting_messages(&waiting.rest).await
        {
            warn!(?error, "Couldn't remove messages that were opened");
        }
    }

    async fn save_waiting_messages<T: Serialize>(&self, messages: &[T]) -> StoreResult<()> {
        self.store().set_custom_value(MESSAGES, serde_json::to_vec(messages)?).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_many_names_do_not_push_out_someone_else() {
        let message = |sender: &str, number: usize| WaitingMessage {
            sender: UserId::parse(format!("@{sender}:localhost")).unwrap(),
            sender_key: Curve25519PublicKey::from_bytes([1; 32]),
            since: MilliSecondsSinceUnixEpoch::now(),
            event: Raw::new(&serde_json::json!({ "number": number })).unwrap().cast_unchecked(),
            from_a_stranger: false,
        };
        let mut rest = vec![message("bob", 0), message("bob", 1)];
        for name in 0..20 {
            rest.extend((0..MESSAGES_PER_USER).map(|n| message(&format!("junk{name}"), n)));
        }
        rest.push(message("carol", 0));

        make_room(&mut rest);

        assert_eq!(rest.len(), MESSAGES_IN_ALL);
        let of = |name: &str| {
            let of_name = rest.iter().filter(|one| one.sender.localpart() == name);
            of_name.map(|one| one.event.get_field("number").unwrap().unwrap()).collect::<Vec<usize>>()
        };
        assert_eq!((of("bob"), of("carol")), (vec![0, 1], vec![0]));
        // The newest ones of the others stay.
        assert_eq!(of("junk7").last(), Some(&(MESSAGES_PER_USER - 1)));
    }

    #[test]
    fn test_of_a_stranger_only_the_first_messages_wait() {
        let message = |number: usize, from_a_stranger: bool| WaitingMessage {
            sender: UserId::parse("@eve:localhost").unwrap(),
            sender_key: Curve25519PublicKey::from_bytes([1; 32]),
            since: MilliSecondsSinceUnixEpoch::now(),
            event: Raw::new(&number).unwrap().cast_unchecked(),
            from_a_stranger,
        };
        let numbers = |rest: &[WaitingMessage]| {
            let all = rest.iter().map(|message| message.event.json().get().parse().unwrap());
            all.collect::<Vec<usize>>()
        };
        let mut rest = vec![];
        // Only the first one comes while nobody has asked for their devices yet.
        let taken = (0..200).filter(|&number| take_in(&mut rest, message(number, number == 0)));
        assert_eq!(taken.count(), MESSAGES_PER_USER);
        assert_eq!(numbers(&rest), (0..MESSAGES_PER_USER).collect::<Vec<_>>());

        // Of others the newest ones.
        let mut rest = vec![];
        assert!((0..200).all(|number| take_in(&mut rest, message(number, false))));
        assert_eq!(numbers(&rest), (100..200).collect::<Vec<_>>());
    }

    #[test]
    fn test_nobody_is_looked_up_all_day() {
        let eve = UserId::parse("@eve:localhost").unwrap();
        let bob = UserId::parse("@bob:localhost").unwrap();
        let mut asked = Asked::default();
        let often = (0..50).filter(|_| asked.may_ask(&eve)).count();
        assert_eq!(often, usize::from(Asked::AT_ONCE));
        assert!(asked.may_ask(&bob));
        assert!(asked.whose_turn_it_is().is_empty());

        // What came in between isn't forgotten.
        for times in asked.0.values_mut() {
            times.since = times.since.checked_sub(Asked::PAUSE).unwrap();
        }
        assert_eq!(asked.whose_turn_it_is(), [eve.clone()]);
        assert!(asked.whose_turn_it_is().is_empty());
        assert!(asked.may_ask(&eve) && asked.may_ask(&bob));
    }

    #[test]
    fn test_a_clock_that_jumped_throws_nothing_away() {
        const DAY: u64 = 24 * 60 * 60;
        let now = MilliSecondsSinceUnixEpoch::now().as_secs();
        let message = WaitingMessage {
            sender: UserId::parse("@bob:localhost").unwrap(),
            sender_key: Curve25519PublicKey::from_bytes([1; 32]),
            since: MilliSecondsSinceUnixEpoch::from_system_time(
                std::time::UNIX_EPOCH + Duration::from_secs(u64::from(now) - (DAYS + 1) * DAY),
            )
            .unwrap(),
            event: Raw::new(&0).unwrap().cast_unchecked(),
            from_a_stranger: false,
        };
        assert!(message.is_too_old());
        // The server says that it's still the day on which the message came.
        crate::verification::set_server_ahead(-(((DAYS + 1) * DAY * 1000) as i64));
        let is_too_old = message.is_too_old();
        crate::verification::set_server_ahead(0);
        assert!(!is_too_old);
    }

    #[test]
    fn test_long_messages_do_not_push_out_someone_else() {
        let message = |sender: &str, length: usize| WaitingMessage {
            sender: UserId::parse(format!("@{sender}:localhost")).unwrap(),
            sender_key: Curve25519PublicKey::from_bytes([1; 32]),
            since: MilliSecondsSinceUnixEpoch::now(),
            event: Raw::new(&"a".repeat(length)).unwrap().cast_unchecked(),
            from_a_stranger: false,
        };
        let mut rest = vec![message("bob", 10)];
        for name in 0..20 {
            rest.extend((0..10).map(|_| message(&format!("junk{name}"), LONGEST)));
        }

        make_room(&mut rest);

        assert!(rest.iter().map(WaitingMessage::len).sum::<usize>() <= BYTES_IN_ALL);
        assert!(rest.len() > 100);
        assert_eq!(rest[0].sender.localpart(), "bob");
    }
}
