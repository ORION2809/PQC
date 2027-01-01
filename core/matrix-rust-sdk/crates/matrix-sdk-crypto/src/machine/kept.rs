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

use ruma::{OwnedUserId, SecondsSinceUnixEpoch, UserId, time::Instant};
use serde::{Deserialize, Serialize};
use tracing::warn;
use vodozemac::Curve25519PublicKey;

use super::OlmMachine;
use crate::{
    CryptoStoreError,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum Kind {
    Key,
    Refusal,
}

/// Somebody who has used up that many isn't an ordinary contact any more, and
/// it's written down. Otherwise all of it would be theirs again with each start
/// of the app, and after each lock.
const NOTED: f64 = 100.;
/// It's written down once for so many.
const AT_ONCE: u32 = 50;
/// Of so many people.
const MOST_NOTED: usize = 1000;
const STORE_KEY: &str = "nacre.kept";

/// How much each person may still send.
#[derive(Debug, Default)]
pub(super) struct Kept {
    left: BTreeMap<(OwnedUserId, Kind), (f64, Instant)>,
    is_loaded: bool,
    unsaved: u32,
}

/// What is left to somebody of one kind, and when that was, in seconds.
type Noted = Vec<(OwnedUserId, Kind, f64, u64)>;

impl Kind {
    fn most(self) -> f64 {
        match self {
            Kind::Key => KEYS,
            Kind::Refusal => REFUSALS,
        }
    }
}

impl Kept {
    fn takes_one(&mut self, user: &UserId, kind: Kind, now: Instant) -> bool {
        let most = kind.most();
        let left = |(left, since): (f64, Instant)| {
            most.min(left + now.saturating_duration_since(since).as_secs_f64() * PER_SECOND)
        };
        let has = self.left.get(&(user.to_owned(), kind)).copied().map_or(most, left);
        if has < 1. {
            return false;
        }
        self.left.insert((user.to_owned(), kind), (has - 1., now));
        if has < most - NOTED {
            self.unsaved += 1;
        }
        true
    }

    fn to_note(&self, now: Instant, seconds: u64) -> Noted {
        let all = self.left.iter().map(|((user, kind), (left, since))| {
            let gone = now.saturating_duration_since(*since).as_secs_f64();
            (user.clone(), *kind, left + gone * PER_SECOND, seconds)
        });
        let mut all: Noted = all.filter(|(_, kind, left, _)| *left < kind.most() - NOTED).collect();
        all.sort_by(|one, other| one.2.total_cmp(&other.2));
        all.truncate(MOST_NOTED);
        all
    }

    fn take_in(&mut self, noted: Noted, now: Instant, seconds: u64) {
        for (user, kind, left, then) in noted {
            let left = left + seconds.saturating_sub(then) as f64 * PER_SECOND;
            self.left.entry((user, kind)).or_insert((left.clamp(0., kind.most()), now));
        }
        self.is_loaded = true;
    }
}

fn seconds() -> u64 {
    SecondsSinceUnixEpoch::now().get().into()
}

impl OlmMachine {
    /// What was written down about it before the app was closed.
    pub(super) async fn load_kept(&self) -> StoreResult<()> {
        if self.inner.kept.lock().is_loaded {
            return Ok(());
        }
        // What can't be read now is read with the next ones. What isn't in order any more begins anew.
        let noted = match self.store().get_value::<Noted>(STORE_KEY).await {
            Err(CryptoStoreError::Backend(error)) if !error.is::<rmp_serde::decode::Error>() => {
                warn!(?error, "How much others may still send isn't known yet");
                return Ok(());
            }
            noted => noted.unwrap_or_default(),
        };
        self.inner.kept.lock().take_in(noted.unwrap_or_default(), Instant::now(), seconds());
        Ok(())
    }

    pub(super) async fn save_kept(&self) -> StoreResult<()> {
        let noted = {
            let mut kept = self.inner.kept.lock();
            if kept.unsaved < AT_ONCE || !kept.is_loaded {
                return Ok(());
            }
            kept.unsaved = 0;
            kept.to_note(Instant::now(), seconds())
        };
        self.store().set_value(STORE_KEY, &noted).await
    }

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

    #[test]
    fn test_a_new_start_gives_nobody_all_of_it_again() {
        let (eve, bob) = (user_id!("@eve:localhost"), user_id!("@bob:localhost"));
        let (mut kept, now) = (Kept::default(), Instant::now());
        for _ in 0..KEYS as usize {
            assert!(kept.takes_one(eve, Kind::Key, now));
        }
        assert!(kept.takes_one(bob, Kind::Key, now));
        assert!(kept.unsaved > 4000);
        let noted = kept.to_note(now, 1_000);
        assert_eq!(noted.len(), 1, "nobody else is noted");

        let mut kept = Kept::default();
        kept.take_in(noted, now, 1_000 + 60 * 60 + 1);
        let taken = (0..200).filter(|_| kept.takes_one(eve, Kind::Key, now)).count();
        assert_eq!(taken, 60);
    }
}
