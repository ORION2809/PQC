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

//! What the server may change about events that this device already has.
//!
//! In the post-quantum mode the stored events may be the only copy left, so
//! they aren't a mere cache of what the server has.

use std::collections::BTreeSet;

use matrix_sdk_base::{
    crypto::{
        Here, NAMED_DELETIONS, SIGNED_DELETIONS,
        olm::{PLACE, WRITTEN, names_of, place_of},
    },
    deserialized_responses::{TimelineEventKind, UnableToDecryptReason},
    event_cache::{Event, store::EventCacheStoreLockGuard},
};
use matrix_sdk_common::serde_helpers::extract_redaction_target;
use ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedUserId, RoomId, UserId,
    events::room::member::MembershipState,
    serde::Raw,
};
use serde_json::Value;
use tracing::warn;

use super::Result;
use crate::Room;

/// An encrypted event that says that its sender deleted a message, with the
/// same proof as in a redaction: `{ "event_id": …, "reason": … }`. It's sent
/// when the server has forgotten the message, because it doesn't pass the
/// redaction on then.
pub const TOLD_DELETION: &str = "io.github.orion2809.deletion";

/// Inside the encrypted message: seconds until it disappears.
const EXPIRES_IN: &str = "io.github.orion2809.expires_in";

/// Nothing that an app writes comes near this. From 128 on it couldn't be read
/// any more, and in a store it lies inside of other things.
const DEEPEST: usize = 60;

/// How many objects and lists of this JSON stand inside each other.
fn depth_of(json: &str) -> usize {
    let (mut now, mut most) = (0_usize, 0);
    let (mut in_string, mut escaped) = (false, false);
    for byte in json.bytes() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            _ if in_string => (),
            b'{' | b'[' => {
                now += 1;
                most = most.max(now);
            }
            b'}' | b']' => now = now.saturating_sub(1),
            _ => (),
        }
    }
    most
}

/// Go through events from the server, before any cache gets them.
///
/// - A redaction only stays if its sender [may redact](may_redact) the event,
///   and [signed](is_signed) it if the event asks for that. Whether it does
///   can't be said of an event that isn't here or that can't be opened yet, so
///   its redaction [waits](waiting).
/// - An encrypted event that we already have stays the way we have it.
/// - An encrypted message that came before as another event is left out.
/// - A [`TOLD_DELETION`] becomes the redaction that it stands for, if we have
///   the event and its sender tells it. The server doesn't know what it says,
///   so nobody else has looked at who may delete what.
/// - An event that is nested too deeply is left out. What stores it couldn't
///   read it again.
pub(super) async fn keep_known_events(
    room: &Room,
    store: &EventCacheStoreLockGuard,
    events: Vec<Event>,
) -> Result<Vec<Event>> {
    let redaction_rules = room.clone_info().room_version_rules_or_default().redaction;
    let mut kept = Vec::with_capacity(events.len());
    let mut events = events;
    events.retain(|event| {
        let fits = depth_of(event.raw().json().get()) <= DEEPEST;
        if !fits {
            warn!(event_id = ?event.event_id(), "Ignoring an event that is nested too deeply");
        }
        fits
    });
    for at in 0..events.len() {
        let Some((redaction, target_id)) = waiting::redaction_in(room, &events[at]) else {
            continue;
        };
        let target = match store.find_event(room.room_id(), &target_id).await? {
            Some(target) => Some(target),
            None => events.iter().find(|event| event.event_id() == Some(&target_id)).cloned(),
        };
        if target.is_some_and(|target| target.sender() == redaction.sender()) {
            events[at] = redaction;
        }
    }

    let mut wait = Vec::new();
    for event in &events {
        if matches!(&event.kind, TimelineEventKind::UnableToDecrypt { utd_info, .. }
            if utd_info.reason == UnableToDecryptReason::RepeatedMessage)
        {
            warn!(event_id = ?event.event_id(), "Ignoring a repeated message");
            continue;
        }

        if let Some(target_id) = extract_redaction_target(event.raw(), &redaction_rules) {
            if names_another(event, &target_id) {
                warn!(event_id = ?event.event_id(), "Ignoring a redaction of two events");
                continue;
            }

            // Rather ask our own copy who sent it.
            let target = match store.find_event(room.room_id(), &target_id).await? {
                Some(target) => Some(target),
                None => events.iter().find(|event| event.event_id() == Some(&target_id)).cloned(),
            };
            let target_sender = target.as_ref().and_then(|target| target.sender());

            if !may_redact(room, event.sender(), target_sender.as_deref()).await {
                // Whoever wrote a message may delete it also after they have left, and the server can pass on that one
                // last. Whether it was theirs shows then.
                if target.is_none() && reason_of(event).is_some() {
                    wait.extend(waiting::Waiting::new(room, event, target_id, true));
                    continue;
                }
                warn!(event_id = ?event.event_id(), ?target_id, "Ignoring a redaction");
                continue;
            }
            let counts = match &target {
                Some(target) => is_signed(room, target, event.sender(), reason_of(event)).await,
                None => false,
            };
            if !counts {
                let is_closed = target.is_none_or(|target| target.kind.is_utd());
                // Which of the reasons it was shows only here.
                let has_signature = reason_of(event).is_some();
                let is_own = event.sender() == target_sender;
                warn!(
                    event_id = ?event.event_id(), ?target_id, is_closed, has_signature, is_own,
                    "Ignoring an unsigned redaction"
                );
                if is_closed || is_own {
                    wait.extend(waiting::Waiting::new(room, event, target_id, is_closed));
                }
                continue;
            }
        }

        let known = match event.event_id() {
            Some(event_id) => store.find_event(room.room_id(), event_id).await?,
            None => None,
        };
        kept.push(match known {
            Some(mut known) if !may_replace(room, &known, event).await => {
                // The redaction itself may never come: the server gives what it left.
                if redacted_by(&known).is_none()
                    && redacted_by(event).is_some_and(|sender| sender == known.sender())
                    && let Some(event_id) = known.event_id().map(ToOwned::to_owned)
                    && let Some(redaction) = redaction_of(event)
                    && let Ok(redaction) = Raw::new(&redaction)
                {
                    let redaction = Event::from_plaintext(redaction.cast_unchecked());
                    let is_closed = known.kind.is_utd();
                    wait.extend(waiting::Waiting::new(room, &redaction, event_id, is_closed));
                }
                known.waiting_on_remote_echo = false;
                known
            }
            _ => event.clone(),
        });
    }
    if !wait.is_empty() {
        waiting::add(&room.client(), wait).await;
    }

    Ok(kept)
}

/// Between [`keep_known_events`] and now, when nobody else can write any more,
/// one of these may have been deleted or opened here. Then what was read before
/// that would come back.
pub(super) async fn keep_what_changed(
    room_id: &RoomId,
    store: &EventCacheStoreLockGuard,
    events: &mut [Event],
) -> Result<()> {
    for event in events {
        let Some(event_id) = event.event_id() else { continue };
        let Some(here) = store.find_event(room_id, event_id).await? else { continue };
        let is_gone = redacted_by(&here).is_some() && redacted_by(event).is_none();
        if is_gone || here.encryption_info().is_some() && event.kind.is_utd() {
            *event = here;
        }
    }
    Ok(())
}

/// These events are going into the chat. Only that makes the messages in them
/// ones that this device has had: the server can also give a new message the ID
/// of one that we know, and then it's dropped.
pub(super) async fn note_in_chat<'a>(room: &Room, events: impl IntoIterator<Item = &'a Event>) {
    let mut seen = BTreeSet::new();
    let messages: Vec<_> = events
        .into_iter()
        // Of two with the same ID only the first one stays.
        .filter(|event| event.event_id().is_some_and(|id| seen.insert(id.to_owned())))
        .filter_map(|event| {
            let info = event.encryption_info()?;
            Some((info.sender.clone(), event.raw().get_field(PLACE).ok()??))
        })
        .collect();
    if messages.is_empty() {
        return;
    }
    let client = room.client();
    let machine = client.olm_machine().await;
    let Some(machine) = machine.as_ref() else { return };
    if let Err(error) = machine.note_in_chat(room.room_id(), &messages).await {
        warn!("Couldn't note which messages came: {error}");
    }
}

/// Whether the given user may redact an event of the target's sender, as far as
/// we know: it's their own event, or they're in the room and have the power
/// level for it.
///
/// Someone who deleted an event of their own may have left since. If we don't
/// know the event, we also don't have anything to lose, so it's enough that
/// they're in the room.
async fn may_redact(
    room: &Room,
    sender: Option<OwnedUserId>,
    target_sender: Option<&UserId>,
) -> bool {
    let Some(sender) = sender else { return false };

    if target_sender == Some(&sender) {
        return true;
    }

    let is_in_room = matches!(
        room.get_member_no_sync(&sender).await,
        Ok(Some(member)) if *member.membership() == MembershipState::Join
    );

    is_in_room
        && (target_sender.is_none()
            || room.power_levels_or_default().await.user_can_redact_event_of_other(&sender))
}

/// Whether an event that we know may be replaced by what the server sends now.
async fn may_replace(room: &Room, known: &Event, new: &Event) -> bool {
    if redacted_by(known).is_some() {
        // What was deleted stays deleted.
        return false;
    }

    let is_decrypted = known.encryption_info().is_some();
    if !is_decrypted && !known.kind.is_utd() {
        // It was never protected.
        return true;
    }

    if let Some(redaction_sender) = redacted_by(new) {
        let reason = redaction_of(new).and_then(|redaction| reason_in(&redaction));
        return may_redact(room, redaction_sender.clone(), known.sender().as_deref()).await
            && is_signed(room, known, redaction_sender, reason).await;
    }

    // For a message that we just sent, the server's copy is the complete one.
    !is_decrypted || (known.waiting_on_remote_echo && is_same_message(known, new))
}

/// Whether two decrypted events are one message: from the same session, with the same content.
fn is_same_message(one: &Event, other: &Event) -> bool {
    let (Some(first), Some(second)) = (one.encryption_info(), other.encryption_info()) else {
        return false;
    };
    let field = |event: &Event, name| event.raw().get_field::<Value>(name).ok().flatten();

    first.sender == second.sender
        && first.session_id() == second.session_id()
        && ["type", "content"].iter().all(|name| field(one, name) == field(other, name))
}

/// Where a redaction says which event it's about depends on the room's version.
/// Not everyone who reads it may know the same version, so it can't say two
/// different things.
fn names_another(redaction: &Event, target_id: &EventId) -> bool {
    let field = |name| redaction.raw().get_field::<Value>(name).ok().flatten();
    let names =
        [field("redacts"), field("content").and_then(|content| content.get("redacts").cloned())];

    names.into_iter().flatten().any(|name| name.as_str() != Some(target_id.as_str()))
}

/// Whether a redaction comes from the event's own sender, as far as the event
/// asks for that.
///
/// The server can put any name on a redaction, and it can make up people who
/// may redact everything. An event that we could decrypt says inside the
/// encryption whether its sender signs redactions. Then nobody else's counts,
/// except when the event was going to disappear by now anyway. If it says
/// nothing, it was sent by an older app. As long as it's closed, nobody knows
/// what it says.
async fn is_signed(
    room: &Room,
    target: &Event,
    sender: Option<OwnedUserId>,
    reason: Option<String>,
) -> bool {
    let asks_for_it = target.encryption_info().is_some()
        && target.raw().get_field::<bool>(SIGNED_DELETIONS).ok().flatten() == Some(true);
    if !asks_for_it && !target.kind.is_utd() {
        return true;
    }
    if is_over(target) {
        return true;
    }
    let (Some(event_id), Some(sender), Some(reason)) = (target.event_id(), sender, reason) else {
        return false;
    };
    if target.sender().as_ref() != Some(&sender) {
        return false;
    }
    let client = room.client();
    let machine = client.olm_machine().await;
    let Some(machine) = machine.as_ref() else { return false };

    machine.is_deletion_signed(&sender, room.room_id(), &event_id, &here(target), &reason).await
}

/// The names of the message that this device has there. What the server writes
/// beside something encrypted isn't one.
pub(crate) fn names_here(event: &Event) -> Vec<String> {
    if event.kind.is_utd() {
        let content = event.raw().get_field::<Raw<Value>>("content").ok().flatten();
        return content.and_then(|content| place_of(&content)).into_iter().collect();
    }
    event.encryption_info().map(|_| names_of(event.raw())).unwrap_or_default()
}

/// What a deletion of this event has to fit.
fn here(event: &Event) -> Here {
    let says_so = event.encryption_info().is_some()
        && event.raw().get_field::<bool>(NAMED_DELETIONS).ok().flatten() == Some(true);
    Here { names: names_here(event), has_to_be_named: says_so || event.kind.is_utd() }
}

/// Whether the time of a disappearing message is over. The app no longer shows
/// it then, and others may clear it away.
///
/// Beside something encrypted the server can write what it likes. So a message
/// that isn't open says nothing about its time.
fn is_over(event: &Event) -> bool {
    // The homeserver says what time it is now, and this device has a clock too.
    is_over_at(event, crate::server_clock::there(), MilliSecondsSinceUnixEpoch::now())
}

fn is_over_at(
    event: &Event,
    there: MilliSecondsSinceUnixEpoch,
    here: MilliSecondsSinceUnixEpoch,
) -> bool {
    if event.kind.is_utd() {
        return false;
    }
    let content = event.raw().get_field::<Value>("content").ok().flatten();
    let seconds = content.and_then(|content| content.get(EXPIRES_IN)?.as_u64());
    let seconds = seconds.filter(|seconds| *seconds > 0);
    let Some((seconds, sent)) = seconds.zip(event.timestamp()) else { return false };
    // The homeserver says when it was sent, and the sender wrote it inside the
    // encryption.
    let written = event.raw().get_field::<u64>(WRITTEN).ok().flatten();
    let sent = u64::from(sent.get()).max(written.unwrap_or(0));
    let end = sent.saturating_add(seconds.saturating_mul(1000));
    end <= u64::from(there.min(here).get())
}

/// Redactions that may be right, though we can't say so yet.
///
/// Someone who starts over with a new identity signs with that from then on.
/// Until we have it, and the user accepted it, their redactions don't count.
///
/// And those of an event that we don't have yet, or whose key is missing. The
/// server gives out the IDs, so it could redact a message before we get to see
/// it, in the name of its sender. Whether the message asks for a signature can
/// only be said once it's here and open.
pub(super) mod waiting {
    use std::{collections::BTreeMap, time::Duration};

    use matrix_sdk_base::{crypto::has_signature, event_cache::Event};
    use ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, serde::Raw};
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use tracing::warn;

    use super::{
        here, is_signed, may_redact, names_here, reason_in, reason_of, redacted_by, redaction_of,
    };
    use crate::{Client, Room, client::WeakClient, event_cache::EventCache};

    const STORE_KEY: &[u8] = b"io.github.orion2809.waiting_deletions";
    /// The server could make up any number of them.
    pub(super) const MOST: usize = if cfg!(test) { 20 } else { 500 };
    const LONGEST: u64 = 90 * 24 * 60 * 60 * 1000;
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static CAME: tokio::sync::Notify = tokio::sync::Notify::const_new();

    /// Only what we need of a redaction, so that nobody chooses how much we
    /// keep.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub(super) struct Waiting {
        room: OwnedRoomId,
        pub(super) redaction: OwnedEventId,
        pub(super) sender: OwnedUserId,
        target: OwnedEventId,
        /// With the signature, if it has one.
        #[serde(default)]
        reason: Option<String>,
        /// Inside the encryption. Then it only counts for messages of its sender.
        #[serde(default)]
        pub(super) told: bool,
        /// When it was sent, as the server says.
        sent: MilliSecondsSinceUnixEpoch,
        /// In milliseconds since 1970.
        since: u64,
    }

    impl Waiting {
        /// Without a signature there's nothing to wait for if the event is open.
        pub(super) fn new(
            room: &Room,
            redaction: &Event,
            target: OwnedEventId,
            is_closed: bool,
        ) -> Option<Self> {
            let reason = reason_of(redaction).filter(|reason| has_signature(reason));
            if reason.is_none() && !is_closed {
                return None;
            }
            Some(Self {
                room: room.room_id().to_owned(),
                redaction: redaction.event_id()?.to_owned(),
                sender: redaction.sender()?,
                target,
                reason,
                told: false,
                sent: redaction.timestamp()?,
                since: now(),
            })
        }

        /// From an event of the type [`TOLD_DELETION`](super::TOLD_DELETION).
        fn told(room: &Room, event: &Event) -> Option<Self> {
            let encryption = event.encryption_info()?;
            let raw = event.raw();
            if raw.get_field::<String>("type").ok().flatten()? != super::TOLD_DELETION {
                return None;
            }
            let content = raw.get_field::<Content>("content").ok().flatten()?;
            Some(Self {
                room: room.room_id().to_owned(),
                redaction: event.event_id()?.to_owned(),
                sender: encryption.sender.clone(),
                target: content.event_id,
                reason: Some(Some(content.reason).filter(|reason| has_signature(reason))?),
                told: true,
                sent: event.timestamp()?,
                since: now(),
            })
        }

        /// The server can give one that it made up the name of another. So the name
        /// alone says nothing.
        fn is_same(&self, other: &Self) -> bool {
            self.redaction == other.redaction
                && self.room == other.room
                && self.target == other.target
                && self.sender == other.sender
                && self.told == other.told
        }

        pub(super) fn event(&self) -> serde_json::Result<Event> {
            let mut content = json!({ "redacts": self.target });
            if let Some(reason) = &self.reason {
                content["reason"] = reason.as_str().into();
            }
            let raw = Raw::new(&json!({
                "type": "m.room.redaction",
                "event_id": self.redaction,
                "sender": self.sender,
                "origin_server_ts": self.sent,
                "redacts": self.target,
                "content": content,
            }))?;
            Ok(Event::from_plaintext(raw.cast_unchecked()))
        }
    }

    /// The deletion of a message by whoever wrote it, for another device.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Deletion {
        /// The message.
        pub event: OwnedEventId,
        /// The event that deleted it.
        pub redaction: OwnedEventId,
        /// Who did.
        pub by: OwnedUserId,
        /// With their signature.
        pub reason: String,
        /// When, as the server says.
        pub at: MilliSecondsSinceUnixEpoch,
    }

    impl Deletion {
        /// If this is our user's own message, and this device emptied it by
        /// itself before the server said anything. That copy has no signature,
        /// but can get one anew.
        ///
        /// Only one that this device could open before. The server can show any
        /// message as deleted that this device never had, and what we sign here
        /// makes it go on the user's other devices.
        #[cfg(feature = "experimental-search")]
        pub(super) fn unsigned_of(event: &Event, own: &ruma::UserId) -> Option<Self> {
            let redaction = redaction_of(event)?;
            let is_own = event.encryption_info().is_some_and(|info| info.sender == own)
                && event.sender().as_deref() == Some(own)
                && redacted_by(event).flatten().as_deref() == Some(own);
            let target = event.event_id().filter(|_| is_own)?.to_owned();
            // A name of its own, because the event exists on no server.
            let name = target.as_str().trim_start_matches('$').replace(':', "-");
            Some(Self {
                redaction: OwnedEventId::try_from(format!("$emptied-{name}")).ok()?,
                event: target,
                by: own.to_owned(),
                reason: String::new(),
                at: serde_json::from_value(redaction.get("origin_server_ts")?.clone()).ok()?,
            })
        }

        fn of(event: &Event) -> Option<Self> {
            let redaction = redaction_of(event)?;
            let field = |name: &str| redaction.get(name).cloned();
            Some(Self {
                event: event.event_id()?.to_owned(),
                redaction: serde_json::from_value(field("event_id")?).ok()?,
                by: redacted_by(event)??,
                reason: reason_in(&redaction).filter(|reason| has_signature(reason))?,
                at: serde_json::from_value(field("origin_server_ts")?).ok()?,
            })
        }
    }

    #[derive(Deserialize)]
    struct Content {
        event_id: OwnedEventId,
        reason: String,
    }

    /// The redaction that an event of the type
    /// [`TOLD_DELETION`](super::TOLD_DELETION) stands for, and of which event.
    pub(super) fn redaction_in(room: &Room, event: &Event) -> Option<(Event, OwnedEventId)> {
        let told = Waiting::told(room, event)?;
        Some((told.event().ok()?, told.target))
    }

    pub(super) async fn load(client: &Client) -> Vec<Waiting> {
        load_for_sure(client).await.unwrap_or_default()
    }

    /// Nothing if they can't be read right now. Whoever took that for none would write over them.
    async fn load_for_sure(client: &Client) -> Option<Vec<Waiting>> {
        match client.state_store().get_custom_value(STORE_KEY).await {
            Ok(saved) => {
                let all: Vec<Waiting> =
                    saved.and_then(|saved| serde_json::from_slice(&saved).ok()).unwrap_or_default();
                note(client, &all);
                Some(all)
            }
            Err(error) => {
                warn!("Couldn't read the redactions that wait: {error}");
                None
            }
        }
    }

    /// Every event that comes asks whether one of them is for it, and there can be
    /// a thousand. So which events they are for is known without reading them.
    fn note(client: &Client, all: &[Waiting]) {
        let Some(cache) = client.event_cache() else { return };
        let all = all.iter().map(|one| (one.room.clone(), one.target.clone())).collect();
        *cache.inner.waiting.lock().expect("not poisoned") = Some(all);
    }

    /// Returns whether that worked.
    async fn save(client: &Client, all: &[Waiting]) -> bool {
        let Ok(value) = serde_json::to_vec(all) else { return true };
        let saved = client.state_store().set_custom_value(STORE_KEY, value).await;
        if let Err(error) = &saved {
            warn!("Couldn't save the redactions that wait: {error}");
        } else {
            note(client, all);
        }
        saved.is_ok()
    }

    fn now() -> u64 {
        MilliSecondsSinceUnixEpoch::now().get().into()
    }

    /// What couldn't be kept yet, and for which device. Its client can end before that works.
    static NOT_KEPT: std::sync::Mutex<BTreeMap<String, Vec<Waiting>>> =
        std::sync::Mutex::new(BTreeMap::new());

    fn device_of(client: &Client) -> String {
        format!("{:?} {:?}", client.user_id(), client.device_id())
    }

    /// Nobody tells of them a second time. So if they can't be kept right now, it's tried
    /// again for as long as the application runs.
    pub(super) async fn add(client: &Client, new: impl IntoIterator<Item = Waiting>) {
        if add_now(client, new.into_iter().collect()).await {
            return;
        }
        let client = WeakClient::from_inner(&client.inner);
        matrix_sdk_common::executor::spawn(async move {
            for pause in [2, 10, 60].into_iter().chain([600; 100]) {
                matrix_sdk_common::sleep::sleep(Duration::from_secs(pause)).await;
                let Some(client) = client.get() else { return };
                if add_now(&client, Vec::new()).await {
                    return;
                }
            }
        });
    }

    /// Returns whether all that there is to keep is kept.
    async fn add_now(client: &Client, new: Vec<Waiting>) -> bool {
        let _turn = TURN.lock().await;
        let device = device_of(client);
        let mut new = new;
        if let Some(before) = NOT_KEPT.lock().expect("not poisoned").remove(&device) {
            new.extend(before);
        }
        let is_kept = keep(client, new.clone()).await;
        if !is_kept {
            new.truncate(MOST);
            NOT_KEPT.lock().expect("not poisoned").insert(device, new);
        }
        is_kept
    }

    async fn keep(client: &Client, new: Vec<Waiting>) -> bool {
        let Some(mut all) = load_for_sure(client).await else { return false };
        let mut is_new = false;
        for new in new {
            match all.iter_mut().find(|one| one.is_same(&new)) {
                // The server can leave the signature out at first.
                Some(one) if one.reason.is_none() && new.reason.is_some() => *one = new,
                Some(_) => continue,
                None => all.push(new),
            }
            is_new = true;
        }
        if !is_new {
            return true;
        }
        // Of those that weren't encrypted the server can make up any number in anybody's
        // name, and of the others a member can make up as many as they like. So neither
        // kind takes anything from the other.
        while let Some(told) =
            [true, false].into_iter().find(|told| {
                all.iter().filter(|one| one.told == *told).count() > MOST
            })
        {
            // The server can make up those without a signature.
            if !told && let Some(oldest) = all.iter().position(|one| !one.told && one.reason.is_none()) {
                all.remove(oldest);
                continue;
            }
            // Whoever has the most of them loses their oldest, so that nobody pushes
            // out someone else's.
            let is_first = |one: &Waiting| one.told == told;
            let mut counts = BTreeMap::<_, usize>::new();
            for one in all.iter().filter(|one| is_first(one)) {
                *counts.entry(&one.sender).or_default() += 1;
            }
            let most = counts.into_iter().max_by_key(|(_, count)| *count);
            // Another device can tell a year of them in any order.
            let oldest = most.and_then(|(who, _)| {
                let of_them = all.iter().enumerate();
                let of_them = of_them.filter(|(_, one)| one.sender == *who && is_first(one));
                let when = |one: &Waiting| one.told.then_some(one.sent);
                of_them.min_by_key(|(at, one)| (when(one), *at)).map(|(at, _)| at)
            });
            if let Some(oldest) = oldest {
                all.remove(oldest);
            }
        }
        let is_saved = save(client, &all).await;
        CAME.notify_one();
        is_saved
    }

    impl EventCache {
        /// If this event says inside the encryption that its sender deleted a
        /// message, our copy of that goes, as with a redaction. Most of them
        /// have become one by now, but its key can come later than the event.
        ///
        /// It's no problem to look at the same event more than once.
        pub async fn look_at_told_deletion(&self, room: &Room, event: &Event) {
            let Some(told) = Waiting::told(room, event) else { return };
            let client = room.client();
            match self.redact_now(&client, &told).await {
                Ok(false) => (),
                Ok(true) => add(&client, [told]).await,
                Err(error) => {
                    warn!("Couldn't look at a deletion: {error}");
                    add(&client, [told]).await;
                }
            }
        }

        /// Another device of this user knows of deletions that this one can't
        /// have heard of. Each only counts with the signature of whoever deleted
        /// the message.
        pub async fn hear_of_deletions(
            &self,
            room: &Room,
            deletions: Vec<Deletion>,
        ) -> super::Result<()> {
            let (cache, _drop_handles) = self.room(room.room_id()).await?;
            let client = room.client();
            let mut waiting = Vec::new();
            for Deletion { event, redaction, by, reason, at } in deletions {
                if !has_signature(&reason) {
                    continue;
                }
                let told = Waiting {
                    room: room.room_id().to_owned(),
                    redaction,
                    sender: by,
                    target: event,
                    reason: Some(reason),
                    told: true,
                    sent: at,
                    since: now(),
                };
                let waits = async {
                    // The server can still pass the message on later.
                    let is_here = cache.find_event(&told.target).await?.is_some();
                    let waits = !is_here || self.redact_now(&client, &told).await?;
                    Ok::<_, super::super::EventCacheError>(waits)
                };
                let waits = waits.await.unwrap_or_else(|error| {
                    warn!("Couldn't look at a deletion: {error}");
                    true
                });
                if waits {
                    waiting.push(told);
                }
            }
            // All at once: each time the whole list is written.
            if !waiting.is_empty() {
                add(&client, waiting).await;
            }
            Ok(())
        }

        /// The signed deletions of a room's messages since then, however old the
        /// messages are: a server can keep more than it says.
        #[cfg(feature = "experimental-search")]
        pub async fn deletions_since(
            &self,
            room: &Room,
            since: MilliSecondsSinceUnixEpoch,
        ) -> super::Result<Vec<Deletion>> {
            let events = self.stored_events(room.room_id()).await?;
            let client = room.client();
            let machine = client.olm_machine().await;
            let mut all = Vec::new();
            for event in &events {
                let mut deletion = Deletion::of(event);
                // The user's own from before they started over: nobody takes that signature
                // any more, so it gets a new one, under the same conditions.
                if let Some(one) = &deletion
                    && one.by == room.own_user_id()
                    && let Some(machine) = machine.as_ref()
                    && !machine
                        .is_deletion_signed(
                            &one.by,
                            room.room_id(),
                            &one.event,
                            &here(event),
                            &one.reason,
                        )
                        .await
                {
                    deletion = None;
                }
                if deletion.is_none()
                    && let Some(own) = Deletion::unsigned_of(event, room.own_user_id())
                    && let Some(machine) = machine.as_ref()
                    && let Some(reason) =
                        machine.sign_deletion(room.room_id(), &own.event, names_here(event)).await
                {
                    deletion = Some(Deletion { reason, ..own });
                }
                all.extend(deletion.filter(|one| one.at >= since));
            }
            Ok(all)
        }

        /// Wait until there's one more redaction that couldn't be checked. What
        /// is missing can have come while it was put aside, and then nothing
        /// else calls for another look.
        pub async fn redaction_waits(&self) {
            CAME.notified().await;
        }

        /// Look again at the redactions that couldn't be checked when they
        /// came. Something about somebody's identity changed since.
        ///
        /// Whoever puts one aside has the room's events locked, and waits for its
        /// turn. So nobody looks at the events here while it's their turn, or
        /// both would wait for ever, and every chat with them.
        pub async fn look_at_waiting_redactions(&self, client: &Client) {
            self.look_again(client, |_| true).await;
        }

        /// The same for those of this event. It's here now, or its key is.
        pub async fn look_at_redactions_of(&self, room: &Room, event: &Event) {
            let Some(id) = event.event_id() else { return };
            // Those that couldn't be kept aren't among them.
            let all_kept = !NOT_KEPT.lock().expect("not poisoned").contains_key(&device_of(&room.client()));
            let of = (room.room_id().to_owned(), id.to_owned());
            if all_kept
                && let Some(known) = &*self.inner.waiting.lock().expect("not poisoned")
                && !known.contains(&of)
            {
                return;
            }
            let is_of = |one: &Waiting| one.target == id && one.room == room.room_id();
            self.look_again(&room.client(), is_of).await;
        }

        async fn look_again(&self, client: &Client, at: impl Fn(&Waiting) -> bool) {
            // Whoever adds one may hold a lock of the rooms, and to redact something takes
            // it. So nobody else has to wait while this looks.
            add_now(client, Vec::new()).await;
            let all = {
                let _turn = TURN.lock().await;
                load(client).await
            };
            let mut done = Vec::new();
            let mut failed = false;
            for one in all.into_iter().filter(at) {
                let waits = self.redact_now(client, &one).await.unwrap_or_else(|error| {
                    warn!("Couldn't look at a redaction again: {error}");
                    failed = true;
                    true
                });
                // A date that is set for a moment ends nothing: only if the server says so as well.
                let end = one.since.saturating_add(LONGEST);
                let is_late = crate::server_clock::there_for_sure()
                    .is_some_and(|there| now().min(there.get().into()) >= end);
                if !waits || is_late {
                    done.push(one);
                }
            }
            // The disk was full at that moment, for example. Nothing else would call for another look before the next
            // start, and until then the message stands there.
            if failed {
                matrix_sdk_common::executor::spawn(async {
                    matrix_sdk_common::sleep::sleep(Duration::from_secs(20)).await;
                    CAME.notify_one();
                });
            }
            if done.is_empty() {
                return;
            }
            let _turn = TURN.lock().await;
            let Some(mut still) = load_for_sure(client).await else { return };
            // One that came with its signature meanwhile is another one.
            still.retain(|one| !done.iter().any(|gone| gone.is_same(one) && gone.reason == one.reason));
            save(client, &still).await;
        }

        /// Whether it still can't be said.
        async fn redact_now(&self, client: &Client, one: &Waiting) -> super::Result<bool> {
            let Some(room) = client.get_room(&one.room) else { return Ok(false) };
            let Ok(redaction) = one.event() else { return Ok(false) };
            let (cache, _drop_handles) = self.room(&one.room).await?;
            let target = cache.find_event(&one.target).await?;
            // It can still come.
            let Some(target) = target else { return Ok(true) };
            if redacted_by(&target).is_some() {
                return Ok(false);
            }
            let is_own = target.sender().as_ref() == Some(&one.sender);
            let sender = target.sender();
            if !is_own
                && (one.told
                    || !may_redact(&room, Some(one.sender.clone()), sender.as_deref()).await)
            {
                return Ok(false);
            }
            if !is_signed(&room, &target, redaction.sender(), reason_of(&redaction)).await {
                return Ok(target.kind.is_utd() || (is_own && one.reason.is_some()));
            }
            cache.insert_redaction(redaction).await?;
            Ok(false)
        }
    }
}

/// The reason that a redaction event gives.
fn reason_of(redaction: &Event) -> Option<String> {
    reason_in(&serde_json::json!({
        "content": redaction.raw().get_field::<Value>("content").ok().flatten()?
    }))
}

fn reason_in(redaction: &Value) -> Option<String> {
    redaction.get("content")?.get("reason")?.as_str().map(ToOwned::to_owned)
}

/// If the event was redacted, the redaction.
fn redaction_of(event: &Event) -> Option<Value> {
    let mut unsigned = event.raw().get_field::<Value>("unsigned").ok().flatten()?;
    let redaction = unsigned.get_mut("redacted_because")?.take();
    (!redaction.is_null()).then_some(redaction)
}

/// If the event was redacted, the sender of the redaction.
pub(super) fn redacted_by(event: &Event) -> Option<Option<OwnedUserId>> {
    let redaction = redaction_of(event)?;
    let sender = redaction.get("sender").and_then(Value::as_str);

    Some(sender.and_then(|sender| UserId::parse(sender).ok()))
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
pub(super) mod tests {
    use std::{ops::Not, sync::Arc};

    use matrix_sdk_base::deserialized_responses::{
        AlgorithmInfo, DecryptedRoomEvent, EncryptionInfo, UnableToDecryptInfo, VerificationState,
    };
    use matrix_sdk_test::{
        JoinedRoomBuilder, TestRoom, User, async_test, event_factory::EventFactory,
    };
    use ruma::{
        RoomVersionId,
        events::{room::member::MembershipState, room::message::RedactedRoomMessageEventContent},
        owned_event_id,
        serde::Raw,
    };

    use super::*;
    use crate::{
        Client,
        test_utils::{assert_event_matches_msg, mocks::MatrixMockServer},
    };

    pub(in super::super) fn decrypted(
        event: impl Into<Raw<ruma::events::AnyTimelineEvent>>,
        sender: User,
    ) -> Event {
        Event::from_decrypted(
            DecryptedRoomEvent {
                event: event.into(),
                encryption_info: Arc::new(EncryptionInfo {
                    sender: sender.into(),
                    sender_device: None,
                    forwarder: None,
                    algorithm_info: AlgorithmInfo::MegolmV1AesSha2 {
                        curve25519_key: "key".to_owned(),
                        sender_claimed_keys: Default::default(),
                        session_id: Some("session".to_owned()),
                    },
                    verification_state: VerificationState::Verified,
                }),
                unsigned_encryption_info: None,
            },
            None,
        )
    }

    fn not_decrypted(sender: User, reason: UnableToDecryptReason) -> Event {
        let event = Raw::from_json_string(
            serde_json::json!({
                "type": "m.room.encrypted", "event_id": "$message", "sender": OwnedUserId::from(sender),
                "origin_server_ts": 1, "content": {
                    "algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "x", "session_id": "session",
                },
            })
            .to_string(),
        )
        .unwrap();

        Event::from_utd(event, UnableToDecryptInfo { session_id: None, reason })
    }

    fn missing_key(sender: User) -> Event {
        not_decrypted(sender, UnableToDecryptReason::MissingMegolmSession { withheld_code: None })
    }

    /// A room with Alice, Bob, Carol, who may delete everyone's messages, and
    /// Ella, who may too, but isn't in the room any more.
    async fn room(server: &MatrixMockServer) -> (Client, Room) {
        let client = server.client_builder().build().await;
        let f = EventFactory::new();
        let room = server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(TestRoom::Default)
                    .add_state_event(f.create(User::Alice, RoomVersionId::V11))
                    .add_state_event(f.member(User::Alice))
                    .add_state_event(f.member(User::Bob))
                    .add_state_event(f.member(User::Carol))
                    .add_state_event(f.member(User::Ella).membership(MembershipState::Leave))
                    .add_state_event(
                        f.power_levels()
                            .set_users([(User::Carol, 50), (User::Ella, 50)])
                            .sender(User::Carol),
                    ),
            )
            .await;

        (client, room)
    }

    #[async_test]
    async fn test_a_redaction_needs_the_right_to_it() {
        let server = MatrixMockServer::new().await;
        let (client, _room) = room(&server).await;
        let f = EventFactory::new();
        let event_id = owned_event_id!("$message");
        let stranger = ruma::user_id!("@nobody:localhost");

        // Each on a message of its own, first in the same sync and then in a later one.
        for (redacter, allowed) in [
            (User::Alice.into(), true),
            (User::Bob.into(), false),
            (User::Carol.into(), true),
            (User::Ella.into(), false),
            (stranger.to_owned(), false),
        ] {
            let redacter: OwnedUserId = redacter;
            for in_one_sync in [true, false] {
                client.event_cache().unwrap().clear_all_rooms().await.unwrap();
                let message = f.text_msg("from last year").sender(User::Alice).event_id(&event_id);
                let redaction = f
                    .redaction(&event_id)
                    .sender(&redacter)
                    .event_id(ruma::event_id!("$redaction"));

                let sync = JoinedRoomBuilder::new(TestRoom::Default).add_timeline_event(message);
                if in_one_sync {
                    server.sync_room(&client, sync.add_timeline_event(redaction)).await;
                } else {
                    server.sync_room(&client, sync).await;
                    server
                        .sync_room(
                            &client,
                            JoinedRoomBuilder::new(TestRoom::Default).add_timeline_event(redaction),
                        )
                        .await;
                }

                let (cache, _drop_handles) =
                    client.event_cache().unwrap().room(TestRoom::Default.into()).await.unwrap();
                let events = cache.events().await.unwrap();
                assert_eq!(redacted_by(&events[0]).is_some(), allowed, "{redacter}");
                // Nobody else gets to see a redaction that doesn't count.
                assert_eq!(events.len(), if allowed { 2 } else { 1 }, "{redacter}");
                if !allowed {
                    assert_event_matches_msg(&events[0], "from last year");
                }
            }
        }
    }

    #[async_test]
    async fn test_a_deletion_counts_when_its_sender_tells_it_inside_the_encryption() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let f = EventFactory::new().room(room.room_id());
        let message_id = owned_event_id!("$message");
        server
            .sync_room(
                &client,
                JoinedRoomBuilder::new(TestRoom::Default).add_timeline_event(
                    f.text_msg("a word too much").sender(User::Alice).event_id(&message_id),
                ),
            )
            .await;
        let event_cache = client.event_cache().unwrap();
        let (cache, _drop_handles) = event_cache.room(room.room_id()).await.unwrap();

        let told = |by: User, reason: &str| {
            Raw::<ruma::events::AnyTimelineEvent>::from_json_string(
                serde_json::json!({
                    "type": TOLD_DELETION, "event_id": "$told", "sender": OwnedUserId::from(by),
                    "origin_server_ts": 5, "content": { "event_id": message_id, "reason": reason },
                })
                .to_string(),
            )
            .unwrap()
        };
        let signed = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
        for (event, counts) in [
            (Event::from_plaintext(told(User::Alice, &signed).cast_unchecked()), false),
            (decrypted(told(User::Bob, &signed), User::Bob), false),
            // Carol may delete everyone's messages, with a redaction that the server passes on.
            (decrypted(told(User::Carol, &signed), User::Carol), false),
            (decrypted(told(User::Alice, "because"), User::Alice), false),
            (decrypted(told(User::Alice, &signed), User::Alice), true),
        ] {
            event_cache.look_at_told_deletion(&room, &event).await;
            let message = cache.find_event(&message_id).await.unwrap().unwrap();
            assert_eq!(redacted_by(&message).is_some(), counts, "{:?}", event.raw());
        }
        assert!(waiting::load(&client).await.is_empty());

        // Whoever shows the chat sees a redaction.
        let event = decrypted(told(User::Alice, &signed), User::Alice);
        let state = cache.state().read().await.unwrap();
        let events = keep_known_events(&room, &state.store, vec![event]).await.unwrap();
        let kind = events[0].raw().get_field::<String>("type").unwrap().unwrap();
        assert_eq!((events.len(), kind.as_str()), (1, "m.room.redaction"));

        // Not of something that we don't have: it can still come, and then it would look deleted.
        let elsewhere = Raw::<ruma::events::AnyTimelineEvent>::from_json_string(
            serde_json::json!({
                "type": TOLD_DELETION, "event_id": "$other", "sender": OwnedUserId::from(User::Bob),
                "origin_server_ts": 5, "content": { "event_id": "$unknown", "reason": signed },
            })
            .to_string(),
        )
        .unwrap();
        for event in
            [decrypted(told(User::Bob, &signed), User::Bob), decrypted(elsewhere, User::Bob)]
        {
            let events = keep_known_events(&room, &state.store, vec![event]).await.unwrap();
            let kind = events[0].raw().get_field::<String>("type").unwrap().unwrap();
            assert_eq!(kind, TOLD_DELETION);
        }
    }

    /// The server gives out the IDs, so it can redact a message in the name of its
    /// sender before that one is here, or before its key is.
    #[async_test]
    async fn test_a_redaction_waits_until_the_message_is_open() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let event_cache = client.event_cache().unwrap();
        let (cache, _drop_handles) = event_cache.room(room.room_id()).await.unwrap();
        let sync = async |event: Event| {
            let event = event.into_raw();
            let update = JoinedRoomBuilder::new(TestRoom::Default).add_timeline_event(event);
            server.sync_room(&client, update).await;
        };
        let mut number = 0;
        for is_closed in [false, true] {
            for (asks, by, counts) in [
                (true, User::Alice, false),
                (true, User::Carol, false),
                (false, User::Alice, true),
                (false, User::Carol, true),
                (false, User::Bob, false),
            ] {
                number += 1;
                let id: ruma::OwnedEventId = format!("$message{number}").try_into().unwrap();
                let what = format!("closed: {is_closed}, asks: {asks}, by {by:?}");
                let is_gone = async || {
                    let found = cache.find_event(&id).await.unwrap();
                    found.map(|found| redacted_by(&found).is_some())
                };
                if is_closed {
                    let closed = missing_key(User::Alice);
                    let mut closed: Value = closed.raw().deserialize_as_unchecked().unwrap();
                    closed["event_id"] = id.as_str().into();
                    let closed = Raw::from_json_string(closed.to_string()).unwrap();
                    let info = UnableToDecryptInfo {
                        session_id: None,
                        reason: UnableToDecryptReason::MissingMegolmSession { withheld_code: None },
                    };
                    let mut state = cache.state().write().await.unwrap();
                    state.save_events([Event::from_utd(closed, info)]).await.unwrap();
                }
                let redaction = EventFactory::new().redaction(&id).sender(by);
                let redaction_id: ruma::OwnedEventId = format!("$gone{number}").try_into().unwrap();
                sync(redaction.event_id(&redaction_id).into_event()).await;
                assert_ne!(is_gone().await, Some(true), "{what}");
                assert!(cache.find_event(&redaction_id).await.unwrap().is_none(), "{what}");

                // Now it's here, or its key is.
                let mut message = serde_json::json!({
                    "type": "m.room.message", "event_id": id, "origin_server_ts": 1_000,
                    "sender": OwnedUserId::from(User::Alice),
                    "content": { "msgtype": "m.text", "body": "still here" },
                });
                if asks {
                    message[SIGNED_DELETIONS] = true.into();
                }
                let message = Raw::from_json_string(message.to_string()).unwrap();
                let message = decrypted(message, User::Alice);
                {
                    let mut state = cache.state().write().await.unwrap();
                    state.save_events([message.clone()]).await.unwrap();
                }
                event_cache.look_at_redactions_of(&room, &message).await;
                assert_eq!(is_gone().await, Some(counts), "{what}");
            }
        }
        assert!(waiting::load(&client).await.is_empty());
    }

    /// What a store wrote down and can't read again would keep all news back.
    #[async_test]
    async fn test_nothing_that_is_nested_too_deeply_comes_in() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room.room_id()).await.unwrap();
        let deep = |id: &str, levels: usize, place: &str| {
            let inside = format!("{}{}", "[".repeat(levels), "]".repeat(levels));
            let json = format!(
                r#"{{"type":"m.room.message","event_id":"{id}","sender":"@bob:localhost","origin_server_ts":1,"content":{{"msgtype":"m.text","body":"[[\"[["}},"{place}":{inside}}}"#
            );
            Event::from_plaintext(Raw::from_json_string(json).unwrap())
        };
        let events = vec![
            deep("$1", 130, "content2"),
            deep("$2", 10, "content2"),
            deep("$3", 100_000, "unsigned"),
        ];
        let state = cache.state().read().await.unwrap();
        let kept = keep_known_events(&room, &state.store, events).await.unwrap();
        let ids: Vec<_> = kept.iter().map(|event| event.event_id().unwrap().as_str()).collect();
        assert_eq!(ids, ["$2"]);
    }

    /// The sync holds the lock of the rooms when it finds a redaction that has to
    /// wait. Whoever looks at those that wait needs the same lock.
    #[async_test]
    async fn test_two_who_look_at_redactions_do_not_wait_for_each_other() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let event_cache = client.event_cache().unwrap().clone();
        let (cache, _drop_handles) = event_cache.room(room.room_id()).await.unwrap();
        let waiting = |id: &str| {
            let redaction = EventFactory::new()
                .redaction(ruma::event_id!("$unknown"))
                .sender(User::Alice)
                .event_id(&ruma::OwnedEventId::try_from(id).unwrap())
                .into_event();
            waiting::Waiting::new(&room, &redaction, owned_event_id!("$unknown"), true)
        };
        waiting::add(&client, waiting("$one")).await;

        let state = cache.state().write().await.unwrap();
        let looks = tokio::spawn({
            let (client, event_cache) = (client.clone(), event_cache.clone());
            async move { event_cache.look_at_waiting_redactions(&client).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!looks.is_finished(), "it needs the lock, or this shows nothing");
        let adds = waiting::add(&client, waiting("$two"));
        tokio::time::timeout(std::time::Duration::from_secs(5), adds).await.expect("no deadlock");
        drop(state);
        looks.await.unwrap();
        assert_eq!(waiting::load(&client).await.len(), 2);
    }

    /// The server can leave the signature out when it shows a deletion first.
    #[async_test]
    async fn test_a_signature_that_comes_later_is_taken() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let waiting = |reason: &str| {
            let redaction = EventFactory::new()
                .redaction(ruma::event_id!("$unknown"))
                .reason(reason)
                .sender(User::Alice)
                .event_id(ruma::event_id!("$gone"))
                .into_event();
            waiting::Waiting::new(&room, &redaction, owned_event_id!("$unknown"), true)
        };
        let signed = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
        for reason in ["because", &signed, "because"] {
            waiting::add(&client, waiting(reason)).await;
        }
        let all = waiting::load(&client).await;
        assert_eq!(all.len(), 1);
        assert!(all[0].event().unwrap().raw().json().get().contains(&signed));
    }

    /// What the server writes beside something encrypted isn't its sender's word.
    #[async_test]
    async fn test_the_server_ends_no_message_that_is_closed() {
        let server = MatrixMockServer::new().await;
        let (_client, room) = room(&server).await;
        let closed = missing_key(User::Alice);
        let mut json: Value = closed.raw().deserialize_as_unchecked().unwrap();
        json["content"][EXPIRES_IN] = 1.into();
        json[WRITTEN] = 1.into();
        let info = UnableToDecryptInfo {
            session_id: None,
            reason: UnableToDecryptReason::MissingMegolmSession { withheld_code: None },
        };
        let closed = Event::from_utd(Raw::from_json_string(json.to_string()).unwrap(), info);
        assert!(!is_signed(&room, &closed, Some(User::Alice.into()), None).await);
    }

    /// This device signs that a message of its user was deleted only if it had the
    /// message, and not for what the server shows it as deleted from the start.
    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_only_what_was_emptied_here_is_signed_anew() {
        let own = OwnedUserId::from(User::Alice);
        let f = EventFactory::new().room(ruma::room_id!("!room:localhost"));
        let emptied = f
            .redacted(User::Alice, RedactedRoomMessageEventContent::new())
            .sender(User::Alice)
            .event_id(ruma::event_id!("$message"));
        let raw = emptied.into_event().into_raw();
        let shown = Event::from_plaintext(raw.clone());
        assert!(waiting::Deletion::unsigned_of(&shown, &own).is_none());
        let had = decrypted(raw.clone().cast_unchecked::<ruma::events::AnyTimelineEvent>(), User::Alice);
        assert!(waiting::Deletion::unsigned_of(&had, &own).is_some());
        let of_bob = decrypted(raw.cast_unchecked::<ruma::events::AnyTimelineEvent>(), User::Bob);
        assert!(waiting::Deletion::unsigned_of(&of_bob, &own).is_none());
    }

    /// The server makes up any number of them. Those that are signed stay.
    #[async_test]
    async fn test_unsigned_redactions_push_no_signed_one_out() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let waiting = |number: usize, reason: &str| {
            let redaction = EventFactory::new()
                .redaction(ruma::event_id!("$unknown"))
                .reason(reason)
                .sender(User::Alice)
                .event_id(&ruma::OwnedEventId::try_from(format!("$gone{number}")).unwrap())
                .into_event();
            waiting::Waiting::new(&room, &redaction, owned_event_id!("$unknown"), true)
        };
        let signed = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
        waiting::add(&client, waiting(0, &signed)).await;
        waiting::add(&client, (1..100).filter_map(|number| waiting(number, "because"))).await;
        let all = waiting::load(&client).await;
        assert_eq!(all.len(), waiting::MOST);
        assert_eq!(all[0].redaction, "$gone0");
        assert_eq!(all.last().unwrap().redaction, "$gone99");
    }

    #[async_test]
    async fn test_what_was_deleted_meanwhile_does_not_come_back() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room.room_id()).await.unwrap();
        let f = EventFactory::new().room(room.room_id());
        let id = owned_event_id!("$message");
        let message = decrypted(f.text_msg("ours").sender(User::Alice).event_id(&id), User::Alice);

        cache.state().write().await.unwrap().save_events([message.clone()]).await.unwrap();
        let mut kept = {
            let state = cache.state().read().await.unwrap();
            keep_known_events(&room, &state.store, vec![message]).await.unwrap()
        };
        assert_event_matches_msg(&kept[0], "ours");
        cache.empty_our_copies(&[id]).await.unwrap();

        let state = cache.state().write().await.unwrap();
        keep_what_changed(room.room_id(), &state.store, &mut kept).await.unwrap();
        assert!(redacted_by(&kept[0]).is_some());
    }

    #[async_test]
    async fn test_a_message_stays_the_way_we_have_it() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room.room_id()).await.unwrap();
        let f = EventFactory::new().room(room.room_id());
        let id = owned_event_id!("$message");

        let message =
            |text: &str| decrypted(f.text_msg(text).sender(User::Alice).event_id(&id), User::Alice);
        let deleted_by = |redacter: OwnedUserId| -> Event {
            f.redacted(redacter, RedactedRoomMessageEventContent::new())
                .sender(User::Alice)
                .event_id(&id)
                .into_event()
        };
        let just_sent = {
            let mut event = message("ours");
            event.waiting_on_remote_echo = true;
            event
        };
        let missing_key = || missing_key(User::Alice);

        for (what, known, new, expected) in [
            ("other words", message("ours"), message("theirs"), Some("ours")),
            ("garbage", message("ours"), missing_key(), Some("ours")),
            ("deleted by Bob", message("ours"), deleted_by(User::Bob.into()), Some("ours")),
            ("deleted by Alice", message("ours"), deleted_by(User::Alice.into()), None),
            ("deleted by Carol", message("ours"), deleted_by(User::Carol.into()), None),
            ("back again", deleted_by(User::Alice.into()), message("theirs"), None),
            ("another in place of our own", just_sent.clone(), message("theirs"), Some("ours")),
            ("our own message, garbage", just_sent, missing_key(), Some("ours")),
            ("the key arrived", missing_key(), message("theirs"), Some("theirs")),
        ] {
            let mut state = cache.state().write().await.unwrap();
            state.save_events([known]).await.unwrap();

            let kept = keep_known_events(&room, &state.store, vec![new]).await.unwrap();

            assert_eq!(kept.len(), 1, "{what}");
            assert!(kept[0].waiting_on_remote_echo.not(), "{what}");
            match expected {
                Some(text) => assert_event_matches_msg(&kept[0], text),
                None => assert!(redacted_by(&kept[0]).is_some(), "{what}"),
            }
        }

        // The server's copy of our own message has its time.
        let just_sent = || {
            let mut event = message("ours");
            event.waiting_on_remote_echo = true;
            event
        };
        let echo = |sender: User| {
            let event = f.text_msg("ours").sender(User::Alice).event_id(&id).server_ts(5);
            decrypted(event, sender)
        };
        let theirs = echo(User::Alice);
        for (new, replaced) in [(theirs, true), (echo(User::Bob), false)] {
            let mut state = cache.state().write().await.unwrap();
            state.save_events([just_sent()]).await.unwrap();

            let kept = keep_known_events(&room, &state.store, vec![new]).await.unwrap();

            let at = kept[0].raw().get_field::<u64>("origin_server_ts").unwrap();
            assert_eq!(at == Some(5), replaced);
        }
    }

    #[async_test]
    async fn test_a_repeated_message_is_left_out() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room.room_id()).await.unwrap();
        let state = cache.state().read().await.unwrap();

        let repeated = not_decrypted(User::Alice, UnableToDecryptReason::RepeatedMessage);
        let events = vec![repeated, missing_key(User::Alice)];

        let kept = keep_known_events(&room, &state.store, events).await.unwrap();
        assert_eq!(kept.len(), 1);
    }
    #[async_test]
    async fn test_a_marked_message_goes_only_with_its_senders_signature() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room.room_id()).await.unwrap();
        let raw = |event: Value| Raw::from_json_string(event.to_string()).unwrap();
        let message = |id: &str, marked: bool, expires_in: Option<u64>| {
            let mut event = serde_json::json!({
                "type": "m.room.message", "event_id": id, "origin_server_ts": 1_000,
                "sender": OwnedUserId::from(User::Alice),
                "content": { "msgtype": "m.text", "body": "ours" },
            });
            if marked {
                event[SIGNED_DELETIONS] = true.into();
            }
            if let Some(seconds) = expires_in {
                event["content"][EXPIRES_IN] = seconds.into();
            }
            decrypted(raw(event), User::Alice)
        };
        let deletion = |by: User, first: &str, second: &str| {
            let event = serde_json::json!({
                "type": "m.room.redaction", "event_id": "$deletion", "origin_server_ts": 2_000,
                "sender": OwnedUserId::from(by), "redacts": first,
                "content": { "redacts": second, "reason": "io.github.orion2809.deletion.1:AAAA" },
            });
            Event::from_plaintext(raw(event).cast_unchecked())
        };

        let state = cache.state().write().await.unwrap();
        for event in [
            message("$plain", false, None),
            message("$marked", true, None),
            message("$over", true, Some(30)),
            message("$later", true, Some(u64::MAX)),
        ] {
            state.store.save_event(room.room_id(), event).await.unwrap();
        }
        // A homeserver that is a year ahead ends nothing, nor does this device's clock
        // alone.
        let at = |seconds: u32| MilliSecondsSinceUnixEpoch((seconds * 1000).into());
        let (early, late) = (at(20), at(90));
        let over = message("$some", true, Some(30));
        for (there, here, is_over) in
            [(early, late, false), (late, early, false), (late, late, true), (early, early, false)]
        {
            assert_eq!(super::is_over_at(&over, there, here), is_over);
        }

        // The homeserver says that it's from long ago, and its sender wrote it now.
        let now = u64::from(MilliSecondsSinceUnixEpoch::now().get());
        let new = decrypted(
            raw(serde_json::json!({
                "type": "m.room.message", "event_id": "$new", "origin_server_ts": 1_000,
                "sender": OwnedUserId::from(User::Alice), SIGNED_DELETIONS: true, WRITTEN: now,
                "content": { "msgtype": "m.text", "body": "ours", EXPIRES_IN: 3600 },
            })),
            User::Alice,
        );
        state.store.save_event(room.room_id(), new).await.unwrap();
        for (by, first, second, counts) in [
            (User::Alice, "$plain", "$plain", true),
            (User::Carol, "$plain", "$plain", true),
            // Without the signature of the one who sent it, whatever power the server gives them.
            (User::Alice, "$marked", "$marked", false),
            (User::Carol, "$marked", "$marked", false),
            // Others may clear away what has disappeared.
            (User::Carol, "$over", "$over", true),
            (User::Bob, "$over", "$over", false),
            (User::Carol, "$later", "$later", false),
            (User::Alice, "$new", "$new", false),
            // Which one it means mustn't depend on who reads it.
            (User::Alice, "$plain", "$marked", false),
            (User::Alice, "$marked", "$plain", false),
        ] {
            let events = vec![deletion(by, first, second)];
            let kept = keep_known_events(&room, &state.store, events).await.unwrap();
            assert_eq!(!kept.is_empty(), counts, "{by:?} deletes {first} {second}");
        }
    }
    #[async_test]
    async fn test_nobody_chooses_how_many_deletions_wait_or_how_long_they_are() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let signature = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
        let deletion = |by: User, id: String, reason: &str| {
            let event = serde_json::json!({
                "type": "m.room.redaction", "event_id": id, "origin_server_ts": 2_000,
                "sender": OwnedUserId::from(by), "redacts": "$message",
                "content": { "redacts": "$message", "reason": reason, "more": "x".repeat(5_000) },
            });
            Event::from_plaintext(Raw::from_json_string(event.to_string()).unwrap())
        };
        let keep = async |by: User, id: String, reason: &str| {
            let target = owned_event_id!("$message");
            let new = waiting::Waiting::new(&room, &deletion(by, id, reason), target, false);
            waiting::add(&client, new).await;
        };

        // Neither is a signature.
        keep(User::Bob, "$long".to_owned(), &format!("{signature}{}", "A".repeat(50_000))).await;
        keep(User::Bob, "$other".to_owned(), "Sorry: a mistake").await;
        assert!(waiting::load(&client).await.is_empty());

        keep(User::Alice, "$first".to_owned(), &signature).await;
        keep(User::Alice, "$first".to_owned(), &signature).await;
        for number in 0..waiting::MOST + 5 {
            keep(User::Bob, format!("$bob{number}"), &signature).await;
        }

        let all = waiting::load(&client).await;
        assert_eq!(all.len(), waiting::MOST);
        assert_eq!(all.iter().filter(|one| one.sender == User::Alice).count(), 1);
        assert_eq!(all.last().unwrap().redaction.as_str(), format!("$bob{}", waiting::MOST + 4));
        assert!(serde_json::to_vec(&all).unwrap().len() < 1_000 * waiting::MOST);
    }

    /// Another device of this user says that a message was deleted that the
    /// server hasn't passed on yet.
    #[async_test]
    async fn test_a_deletion_that_was_heard_of_waits_for_its_message() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let deletion = |reason: &str| waiting::Deletion {
            event: owned_event_id!("$later"),
            redaction: owned_event_id!("$redaction"),
            by: User::Bob.into(),
            reason: reason.to_owned(),
            at: MilliSecondsSinceUnixEpoch(2_000_u32.into()),
        };
        let cache = client.event_cache().unwrap();
        cache.hear_of_deletions(&room, vec![deletion("Because")]).await.unwrap();
        assert!(waiting::load(&client).await.is_empty());
        let signature = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
        cache.hear_of_deletions(&room, vec![deletion(&signature)]).await.unwrap();
        assert_eq!(waiting::load(&client).await.len(), 1);
    }

    /// A new device hears of a year of them, in any order, and the newest are
    /// those that the server could still undo.
    #[async_test]
    async fn test_of_too_many_deletions_the_newest_wait() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let signature = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
        let many = u32::try_from(waiting::MOST).unwrap() + 5;
        let deletion = |number: u32| waiting::Deletion {
            event: format!("$message{number}").try_into().unwrap(),
            redaction: format!("${number}").try_into().unwrap(),
            by: User::Bob.into(),
            reason: signature.clone(),
            at: MilliSecondsSinceUnixEpoch((1_000 * number).into()),
        };
        let all = (0..many).rev().map(deletion).collect();
        client.event_cache().unwrap().hear_of_deletions(&room, all).await.unwrap();
        let waits = waiting::load(&client).await;
        assert_eq!(waits.len(), waiting::MOST);
        assert!(waits.iter().all(|one| one.redaction.as_str()[1..].parse::<u32>().unwrap() >= 5));
    }

    /// The server gives one that it made up the name of the one that is still to
    /// come, or makes up as many as fit.
    #[async_test]
    async fn test_what_the_server_made_up_pushes_no_deletion_out() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let signature = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
        let made_up = |id: String| {
            let event = serde_json::json!({
                "type": "m.room.redaction", "event_id": id, "origin_server_ts": 2_000,
                "sender": OwnedUserId::from(User::Bob), "redacts": "$message",
                "content": { "redacts": "$message", "reason": signature },
            });
            let event = Event::from_plaintext(Raw::from_json_string(event.to_string()).unwrap());
            waiting::Waiting::new(&room, &event, owned_event_id!("$message"), true)
        };
        waiting::add(&client, made_up("$deletion".to_owned())).await;
        let deletion = waiting::Deletion {
            event: owned_event_id!("$message"),
            redaction: owned_event_id!("$deletion"),
            by: User::Bob.into(),
            reason: signature.clone(),
            at: MilliSecondsSinceUnixEpoch(2_000_u32.into()),
        };
        client.event_cache().unwrap().hear_of_deletions(&room, vec![deletion]).await.unwrap();
        let told = async || waiting::load(&client).await.iter().filter(|one| one.told).count();
        assert_eq!(told().await, 1);
        for number in 0..waiting::MOST + 5 {
            waiting::add(&client, made_up(format!("$other{number}"))).await;
        }
        assert_eq!(waiting::load(&client).await.len(), waiting::MOST + 1);
        assert_eq!(told().await, 1);
    }

    /// The server gives what a redaction left of a message, and not always the
    /// redaction itself. Until its signature can be checked, it waits all the same.
    #[async_test]
    async fn test_a_deletion_that_comes_with_the_emptied_message_waits_too() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room.room_id()).await.unwrap();
        let ours = serde_json::json!({
            "type": "m.room.message", "event_id": "$marked", "origin_server_ts": 1_000,
            "sender": OwnedUserId::from(User::Alice), SIGNED_DELETIONS: true,
            "content": { "msgtype": "m.text", "body": "ours" },
        });
        let ours = decrypted(Raw::from_json_string(ours.to_string()).unwrap(), User::Alice);
        let state = cache.state().write().await.unwrap();
        state.store.save_event(room.room_id(), ours).await.unwrap();

        for (by, id) in [(User::Bob, "$bobs"), (User::Alice, "$alices")] {
            let signature = format!("io.github.orion2809.deletion.1:{}", "A".repeat(86));
            let emptied = serde_json::json!({
                "type": "m.room.encrypted", "event_id": "$marked", "origin_server_ts": 1_000,
                "sender": OwnedUserId::from(User::Alice), "content": {},
                "unsigned": { "redacted_because": {
                    "type": "m.room.redaction", "event_id": id, "origin_server_ts": 2_000,
                    "sender": OwnedUserId::from(by), "redacts": "$marked",
                    "content": { "redacts": "$marked", "reason": signature },
                } },
            });
            let emptied = Raw::from_json_string(emptied.to_string()).unwrap();
            let events = vec![Event::from_plaintext(emptied)];
            let kept = keep_known_events(&room, &state.store, events).await.unwrap();
            assert!(redacted_by(&kept[0]).is_none());
        }

        let all = waiting::load(&client).await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].redaction.as_str(), "$alices");
    }

    /// Nobody checks the numbers inside the encryption. A message with one that
    /// Matrix' signed form doesn't know can be redacted all the same.
    #[async_test]
    async fn test_a_message_with_an_odd_number_can_be_emptied() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let (cache, _drop_handles) =
            client.event_cache().unwrap().room(room.room_id()).await.unwrap();
        for (what, extra) in [
            ("nothing special", serde_json::json!(1)),
            ("a half", serde_json::json!(0.5)),
            ("a large number", serde_json::json!(9_007_199_254_740_993_u64)),
        ] {
            for way in ["ended", "deleted by Alice", "deleted by Carol"] {
                client.event_cache().unwrap().clear_all_rooms().await.unwrap();
                let id = owned_event_id!("$message");
                let event = serde_json::json!({
                    "type": "m.room.message", "event_id": id, "origin_server_ts": 1_000,
                    "sender": OwnedUserId::from(User::Alice),
                    "content": { "msgtype": "m.text", "body": "lighthouse", "x": extra },
                });
                let event =
                    decrypted(Raw::from_json_string(event.to_string()).unwrap(), User::Alice);
                cache.state().write().await.unwrap().save_events([event]).await.unwrap();
                if way == "ended" {
                    cache.empty_our_copies(&[id.clone()]).await.unwrap();
                } else {
                    let by = if way.ends_with("Alice") { User::Alice } else { User::Carol };
                    let redaction = EventFactory::new()
                        .redaction(&id)
                        .sender(by)
                        .event_id(ruma::event_id!("$redaction"));
                    server
                        .sync_room(
                            &client,
                            JoinedRoomBuilder::new(TestRoom::Default).add_timeline_event(redaction),
                        )
                        .await;
                }
                let left = cache.find_event(&id).await.unwrap().unwrap();
                let words = left.raw().json().get().contains("lighthouse");
                assert!(!words, "{what}, {way}");
            }
        }
    }

    /// If the app ends before it has looked at what was stored, the next start
    /// hears of it.
    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_rooms_with_events_that_nobody_has_seen_are_remembered() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let cache = client.event_cache().unwrap();
        let mut stored = cache.subscribe_to_stored_events();
        let event = EventFactory::new().text_msg("hello").sender(User::Alice);
        let event = event.event_id(ruma::event_id!("$hello"));
        server
            .sync_room(&client, JoinedRoomBuilder::new(TestRoom::Default).add_timeline_event(event))
            .await;
        let (id, _) = stored.recv().await.unwrap();
        assert_eq!(cache.rooms_with_unseen_events().await, [room.room_id().to_owned()]);
        cache.has_seen_stored_events(&id).await;
        assert_eq!(cache.rooms_with_unseen_events().await.len(), 1);
        while stored.try_recv().is_ok() {
            cache.has_seen_stored_events(&id).await;
        }
        // Once for each time that it was asked above.
        cache.has_seen_stored_events(&id).await;
        cache.has_seen_stored_events(&id).await;
        // The search index still needs a moment.
        for _ in 0..100 {
            if cache.inner.linked_chunk_update_sender.is_done_with(&id).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(cache.rooms_with_unseen_events().await.is_empty());
    }

    /// Somebody was out of the room when a message was redacted, and the server
    /// shows what it left. The message isn't loaded at that moment. Whoever keeps
    /// its words or its files hears of it all the same.
    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_what_was_redacted_meanwhile_goes_from_everywhere() {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let cache = client.event_cache().unwrap();
        let mut stored = cache.subscribe_to_stored_events();
        let (room_cache, _guard) = cache.room(room.room_id()).await.unwrap();
        let (one, other) = (owned_event_id!("$one"), owned_event_id!("$other"));
        let f = EventFactory::new().room(room.room_id()).sender(User::Alice);
        let finds = async |word: &str| room.search(word, 5, None).await.unwrap().events.len();

        let events = vec![
            decrypted(f.text_msg("harbour").event_id(&one), User::Alice),
            decrypted(f.text_msg("ferry").event_id(&other), User::Alice),
        ];
        room_cache.state().write().await.unwrap().save_events(events.clone()).await.unwrap();
        let sender = &cache.inner.linked_chunk_update_sender;
        sender.will_store(room.room_id(), None).await;
        sender.send_to_search_index(room.room_id().to_owned(), events);
        for _ in 0..100 {
            if finds("harbour").await + finds("ferry").await == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(finds("harbour").await + finds("ferry").await, 2);
        while stored.try_recv().is_ok() {
            cache.has_seen_stored_events(room.room_id()).await;
        }

        let left = f.redacted(User::Alice, RedactedRoomMessageEventContent::new()).event_id(&other);
        let left = [left.into_event()];
        room_cache.state().write().await.unwrap().redact_as_these(&left).await.unwrap();
        let (_, told) = stored.try_recv().unwrap();
        assert!(told.iter().any(|event| event.event_id() == Some(&*other)));
        cache.has_seen_stored_events(room.room_id()).await;
        for _ in 0..100 {
            if finds("ferry").await == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!((finds("harbour").await, finds("ferry").await), (1, 0));

        // The same once more is no news, and nothing waits for anybody.
        room_cache.state().write().await.unwrap().redact_as_these(&left).await.unwrap();
        assert!(stored.try_recv().is_err());
        assert!(cache.rooms_with_unseen_events().await.is_empty());
    }

    /// If the app ends after something was stored and before the search index
    /// has it, the next start brings it there.
    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_what_the_search_index_missed_comes_there_after_the_next_start() {
        comes_there_after_the_next_start(false).await;
    }

    /// The same without going through all of the room.
    #[cfg(feature = "experimental-search")]
    #[async_test]
    async fn test_only_what_was_missed_is_looked_at_after_the_next_start() {
        comes_there_after_the_next_start(true).await;
    }

    #[cfg(feature = "experimental-search")]
    async fn comes_there_after_the_next_start(is_known: bool) {
        let server = MatrixMockServer::new().await;
        let (client, room) = room(&server).await;
        let cache = client.event_cache().unwrap();
        let _stored = cache.subscribe_to_stored_events();
        let (room_cache, _guard) = cache.room(room.room_id()).await.unwrap();
        let (first, second, third) =
            (owned_event_id!("$first"), owned_event_id!("$second"), owned_event_id!("$third"));
        let f = EventFactory::new().room(room.room_id()).sender(User::Alice);
        let finds = async |word: &str| room.search(word, 5, None).await.unwrap().events.len();

        // Two messages that the index has.
        let events = vec![
            decrypted(f.text_msg("harbour").event_id(&first), User::Alice),
            decrypted(f.text_msg("ferry").event_id(&second), User::Alice),
        ];
        room_cache.state().write().await.unwrap().save_events(events.clone()).await.unwrap();
        let sender = &cache.inner.linked_chunk_update_sender;
        sender.will_store(room.room_id(), None).await;
        sender.send_to_search_index(room.room_id().to_owned(), events);
        for _ in 0..100 {
            if finds("harbour").await + finds("ferry").await == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(finds("harbour").await + finds("ferry").await, 2);
        cache.has_seen_stored_events(room.room_id()).await;

        // The first one changes, the second one goes, and a third one comes. The
        // app has seen all that when it ends, but the index has none of it.
        let changed = vec![owned_event_id!("$edit"), third.clone(), second.clone()];
        // One that couldn't be stored any more.
        let changed = changed.into_iter().chain([owned_event_id!("$never")]).collect();
        sender.will_store(room.room_id(), is_known.then_some(changed)).await;
        let edit = f.text_msg("* lighthouse").edit(
            &first,
            ruma::events::room::message::RoomMessageEventContentWithoutRelation::text_plain(
                "lighthouse",
            ),
        );
        let events = vec![
            decrypted(edit.event_id(ruma::event_id!("$edit")), User::Alice),
            decrypted(f.text_msg("island").event_id(&third), User::Alice),
        ];
        let gone = f
            .redacted(User::Alice, RedactedRoomMessageEventContent::new())
            .event_id(&second)
            .into_event();
        let mut state = room_cache.state().write().await.unwrap();
        state.save_events(events).await.unwrap();
        state.save_events([gone]).await.unwrap();
        drop(state);
        cache.has_seen_stored_events(room.room_id()).await;
        assert_eq!(finds("lighthouse").await + finds("island").await, 0);

        // The next start.
        sender.forget_what_is_under_way().await;
        let all_of = cache.rooms_with_unseen_events().await;
        assert_eq!(all_of.len(), if is_known { 0 } else { 1 });
        for _ in 0..100 {
            if finds("island").await == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let words = ["harbour", "ferry", "lighthouse", "island"];
        let mut found = Vec::new();
        for word in words {
            found.push(finds(word).await);
        }
        assert_eq!(found, [0, 0, 1, 1], "{words:?}");
    }
}
