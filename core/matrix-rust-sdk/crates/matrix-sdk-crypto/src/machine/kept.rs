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

//! Not part of the upstream SDK: what other people can make this device keep.
//!
//! Whoever knows a user ID can send things to that person's devices that show
//! nowhere, without having a room with them. Some of these are kept for good:
//! keys of rooms, notes that somebody won't give one, and Olm sessions. So a
//! stranger could fill a phone with them without its owner seeing anything.

use std::collections::BTreeMap;

use ruma::{OwnedUserId, UserId, time::Instant};
use tracing::warn;
use vodozemac::Curve25519PublicKey;

use super::OlmMachine;
use crate::{
    store::{
        Result as StoreResult, Store,
        types::{Changes, RoomKeyWithheldEntry},
    },
    types::events::room_key_withheld::{
        CommonWithheldCodeContent, MegolmV1AesSha2WithheldContent, RoomKeyWithheldContent,
        RoomKeyWithheldEvent,
    },
};

/// So many at once from one person. A key less is a message that stays closed,
/// so this is far more than somebody needs who wrote in many rooms while this
/// device was away.
const KEYS: f64 = 5000.;
const REFUSALS: f64 = 500.;
/// After that, one a minute.
const PER_SECOND: f64 = 1. / 60.;
/// So many Olm sessions with one device. A usual one has very few.
const SESSIONS: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Key,
    Refusal,
}

/// How much each person may still send.
#[derive(Debug, Default)]
pub(super) struct Kept(BTreeMap<(OwnedUserId, Kind), (f64, Instant)>);

impl Kept {
    fn takes_one(&mut self, user: &UserId, kind: Kind, now: Instant) -> bool {
        let most = if kind == Kind::Key { KEYS } else { REFUSALS };
        let left = |(left, since): (f64, Instant)| {
            most.min(left + now.saturating_duration_since(since).as_secs_f64() * PER_SECOND)
        };
        let has = self.0.get(&(user.to_owned(), kind)).copied().map_or(most, left);
        if has < 1. {
            return false;
        }
        self.0.insert((user.to_owned(), kind), (has - 1., now));
        true
    }
}

impl OlmMachine {
    /// Whether one more of this kind from this person is kept.
    pub(super) fn keeps(&self, user: &UserId, kind: Kind) -> bool {
        // The other devices of this user have no reason to fill this one.
        let takes = user == self.user_id()
            || self.inner.kept.lock().takes_one(user, kind, Instant::now());
        if !takes {
            warn!(?user, ?kind, "Too many from this person, so this one isn't kept");
        }
        takes
    }

    /// Only what's needed of a note that somebody won't give a key. Anything
    /// can be written in one, and it isn't even encrypted.
    pub(super) fn only_what_counts(event: &RoomKeyWithheldEvent) -> Option<RoomKeyWithheldEntry> {
        use MegolmV1AesSha2WithheldContent::*;

        let RoomKeyWithheldContent::MegolmV1AesSha2(content) = &event.content else { return None };
        let short = |content: &CommonWithheldCodeContent| {
            let device = content.from_device.clone().unwrap_or_else(|| "".into());
            let fits = content.session_id.len() <= 255 && device.as_str().len() <= 255;
            fits.then(|| {
                Box::new(CommonWithheldCodeContent::new(
                    content.room_id.clone(),
                    content.session_id.clone(),
                    content.sender_key,
                    device,
                ))
            })
        };
        let content = match content {
            BlackListed(content) => BlackListed(short(content)?),
            Unverified(content) => Unverified(short(content)?),
            Unauthorised(content) => Unauthorised(short(content)?),
            Unavailable(content) => Unavailable(short(content)?),
            HistoryNotShared(_) | NoOlm(_) => return None,
        };
        Some(RoomKeyWithheldEntry {
            sender: event.sender.clone(),
            content: RoomKeyWithheldContent::MegolmV1AesSha2(content),
        })
    }
}

/// Forgets the sessions with a device that weren't used for the longest time,
/// once there are too many. Those that nobody proved go first, so that made-up
/// ones can't push out the others.
pub(crate) async fn forget_oldest_sessions(
    store: &Store,
    sender_key: Curve25519PublicKey,
    changes: &mut Changes,
) -> StoreResult<()> {
    let Some(sessions) = store.get_sessions(&sender_key.to_base64()).await? else {
        return Ok(());
    };
    let mut sessions = sessions.lock().await;

    while sessions.len() > SESSIONS {
        let oldest = (0..sessions.len())
            .min_by_key(|at| (sessions[*at].is_proven(), sessions[*at].last_use_time));
        let session = sessions.remove(oldest.unwrap_or_default());
        changes.sessions.retain(|other| other.session_id() != session.session_id());
        changes.forgotten_sessions.push(session);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ruma::{time::Instant, user_id};

    use super::{KEYS, Kept, Kind, REFUSALS};

    #[test]
    fn test_what_one_person_sends_has_an_end() {
        let (eve, bob) = (user_id!("@eve:localhost"), user_id!("@bob:localhost"));
        let mut kept = Kept::default();
        let start = Instant::now();

        let mut taken = |user, kind, now| {
            (0..2 * KEYS as usize).filter(|_| kept.takes_one(user, kind, now)).count()
        };
        assert_eq!(taken(eve, Kind::Key, start), KEYS as usize);
        assert_eq!(taken(eve, Kind::Refusal, start), REFUSALS as usize);
        // Somebody else has nothing to do with it.
        assert_eq!(taken(bob, Kind::Key, start), KEYS as usize);

        let hour = Duration::from_secs(60 * 60 + 1);
        assert_eq!(taken(eve, Kind::Key, start + hour), 60);
        assert_eq!(taken(eve, Kind::Refusal, start + 1000 * hour), REFUSALS as usize);
    }
}
