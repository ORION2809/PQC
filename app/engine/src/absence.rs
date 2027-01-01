//! When this device was away for longer than the server keeps messages.
//!
//! What was written in the first part of such a time is gone from the server and never gets here.
//! The app can't know whether there was anything, but it can say where something may be missing. And the
//! user's other devices know what was deleted meanwhile, see `own.rs`.

use std::sync::Arc;

use matrix_sdk::Client;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::{
    Active, Engine, Error, Result,
    disappearing::{internal, now},
};

const LAST_ONLINE: &[u8] = b"nacre.last_online";
/// The same by the clock of this device and by the server's, each for itself.
const LAST_BY_BOTH: &[u8] = b"nacre.absence.both";
/// The last time that this device was away for long by both clocks: since when, and when it was back.
const LAST_LONG: &[u8] = b"nacre.absence.long";
/// This app turned out to be put back to an older state, and nobody has read that yet.
const WENT_BACK: &[u8] = b"nacre.went_back";
/// From when until when this device was away, while it isn't known yet how long the server keeps messages.
const AWAY: &[u8] = b"nacre.away";
const ABSENCES: &[u8] = b"nacre.absences";
/// For how many days the server kept messages when it was last asked. Nothing if it said that it keeps all.
const KEEPS: &[u8] = b"nacre.server_keeps";
/// When it was asked.
const ASKED: &[u8] = b"nacre.server_keeps.asked";
const DAY: u64 = 24 * 60 * 60 * 1000;
/// What a server keeps that says nothing about it.
const USUAL: u64 = 30;
/// After so long the user's other devices are asked, whatever the server says about how long it keeps messages.
const LONG: u64 = 7 * DAY;
/// More of them help nobody.
const MOST: usize = 20;

/// Messages that were sent between the two, in milliseconds since 1970, may never have come.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Absence {
    pub(crate) from: u64,
    pub(crate) to: u64,
    /// How long the server keeps messages.
    pub(crate) days: u32,
}

fn absence(last: u64, now: u64, days: u32) -> Option<Absence> {
    let to = now.saturating_sub(u64::from(days) * DAY);
    (last < to).then_some(Absence {
        from: last,
        to,
        days,
    })
}

/// Since when this device was away, if one of the clocks says that it was for long.
fn long_ago(before: Option<(u64, u64)>, now: (u64, u64)) -> Option<u64> {
    let (here, there) = before?;
    // Nothing if the server hadn't told the time by then.
    let is_known = there > 0;
    let is_long =
        now.0.saturating_sub(here) > LONG || is_known && now.1.saturating_sub(there) > LONG;
    is_long.then_some(if is_known { here.min(there) } else { here })
}

/// Whether it was away for long by every clock that is known. One of them can have been wrong for a while.
fn for_long(before: (u64, u64), now: (u64, u64)) -> bool {
    let (here, there) = before;
    let is_known = there > 0 && now.1 > 0;
    now.0.saturating_sub(here) > LONG && (!is_known || now.1.saturating_sub(there) > LONG)
}

/// Whether this device was away for over a week after that was written. What a wrong clock wrote down a minute ago can look
/// as old.
pub(crate) async fn was_long_since(client: &Client, written: u64) -> Result<bool> {
    let store = client.state_store();
    // In this order, since they are written down the other way round.
    let both = store.get_custom_value(LAST_BY_BOTH).await?;
    let both = both.and_then(|one| serde_json::from_slice::<(u64, u64)>(&one).ok());
    let there = crate::clock::there_for_sure().unwrap_or(0);
    let now = (now(), there.max(crate::clock::latest()));
    if both.is_some_and(|before| for_long(before, now)) {
        return Ok(true);
    }
    let long = store.get_custom_value(LAST_LONG).await?;
    let back = long.and_then(|back| serde_json::from_slice::<u64>(&back).ok());
    Ok(back.is_some_and(|back| written < back))
}

impl Active {
    /// For so long the server has the files of a message, in milliseconds, as far as this device knows.
    pub(crate) async fn files_last(&self) -> u64 {
        files_last(&self.client).await
    }
}

pub(crate) async fn files_last(client: &Client) -> u64 {
    let store = client.state_store();
    let known = store.get_custom_value(KEEPS).await.ok().flatten();
    let days = known.and_then(|days| serde_json::from_slice::<Option<u32>>(&days).ok());
    days.flatten().map_or(USUAL, u64::from) * DAY
}

impl Engine {
    /// Files of a server that keeps them longer, or not as long, are fetched accordingly. Asked once a day.
    async fn look_how_long_files_last(&self, active: &Active) {
        let store = active.client.state_store();
        let last = store.get_custom_value(ASKED).await.ok().flatten();
        let last = last.and_then(|last| serde_json::from_slice::<u64>(&last).ok());
        if last.is_some_and(|last| now().abs_diff(last) < DAY) {
            return;
        }
        self.server_kept(active).await;
        // It didn't answer, and is asked again the next time.
        if !matches!(store.get_custom_value(KEEPS).await, Ok(Some(_))) {
            return;
        }
        if let Err(error) = save_one(active, ASKED, &now()).await {
            tracing::warn!(
                "Couldn't note when the server was asked how long it keeps files: {error}"
            );
        }
    }

    /// For how many days the server keeps messages, if it says so.
    pub(crate) async fn server_keeps(&self, active: &Active) -> Result<Option<u32>> {
        let address = active.client.homeserver();
        let address = address.join("/.well-known/nacre/keep").map_err(internal)?;
        let answer = crate::http::client().get(address).send().await;
        let answer = answer.map_err(|error| Error::new("offline", error.to_string()))?;
        if answer.status().as_u16() == 404 {
            return Ok(None);
        }
        // Something is wrong with the server right now. That's no answer.
        let answer = answer.error_for_status();
        let answer = answer.map_err(|error| Error::new("offline", error.to_string()))?;
        let text = answer.text().await;
        let text = text.map_err(|error| Error::new("offline", error.to_string()))?;
        Ok(text.trim().parse::<u32>().ok().filter(|days| *days > 0))
    }

    /// The same, and without a connection what it said the last time.
    pub(crate) async fn server_kept(&self, active: &Active) -> Option<u32> {
        let store = active.client.state_store();
        match self.server_keeps(active).await {
            Ok(days) => {
                let days_now = json!(days).to_string().into_bytes();
                if let Err(error) = store.set_custom_value(KEEPS, days_now).await {
                    tracing::warn!("Couldn't note how long the server keeps messages: {error}");
                }
                days
            }
            Err(_) => {
                let known = store.get_custom_value(KEEPS).await.ok().flatten()?;
                serde_json::from_slice(&known).ok().flatten()
            }
        }
    }

    /// This device is online. To be called when it gets there, and now and then while it is.
    /// Returns whether the server said what happened meanwhile.
    pub(crate) async fn note_online(&self, active: &Arc<Active>) -> bool {
        self.look_how_long(active).await;
        if crate::clock::is_far_off() {
            self.emit("app.wrong_date", json!({ "connects": true }));
        }
        self.look_how_long_files_last(active).await;
        self.look_who_signed_in(active).await;
        let answer = crate::own::ask_what_happened(&active.client).await;
        match &answer {
            Ok(true) => self.emit("trust.nobody_tells", serde_json::json!({})),
            Ok(false) => (),
            Err(error) => {
                tracing::warn!("Couldn't ask what happened meanwhile, it's tried again: {error}");
            }
        }
        answer.is_ok()
    }

    /// To be called every minute as well: it shows at any time.
    pub(crate) async fn look_if_from_a_copy(&self, active: &Active) {
        let told = async {
            let (encryption, store) = (active.client.encryption(), active.client.state_store());
            if encryption.is_from_a_copy().await? {
                let since = now().saturating_sub(DAY);
                crate::own::note_absence(&active.client, since).await?;
                store.set_custom_value(WENT_BACK, vec![1]).await?;
                encryption.told_that_its_from_a_copy().await?;
            }
            // Until somebody was there to read it.
            if store.get_custom_value(WENT_BACK).await?.is_some() {
                self.emit("account.went_back", json!({}));
            }
            Ok::<_, crate::error::Error>(())
        };
        if let Err(error) = told.await {
            tracing::warn!(
                "The others aren't asked about the lost time, it's tried again: {error}"
            );
        }
    }

    pub(crate) async fn heard_it_went_back(&self, active: &Active) -> Result<()> {
        let store = active.client.state_store();
        store.remove_custom_value(WENT_BACK).await?;
        Ok(())
    }

    async fn look_how_long(&self, active: &Arc<Active>) {
        let store = active.client.state_store();
        // What came in the lost time is gone from the server, and nobody else says who was removed then.
        self.look_if_from_a_copy(active).await;
        // Otherwise "now" would be written over it, and nobody would hear that something can be missing.
        let Ok(last) = store.get_custom_value(LAST_ONLINE).await else {
            return tracing::warn!("When this device was online last can't be read now");
        };
        let last = last.and_then(|last| serde_json::from_slice::<u64>(&last).ok());
        // Both clocks have to say so. The one here can be set to any day for a moment, and the server
        // could explain with it why messages are missing.
        let there = crate::clock::there_for_sure();
        let latest = there.unwrap_or(0).max(crate::clock::latest());
        self.ask_if_either_says_so(active, last, (now(), latest))
            .await;
        let Some(there) = there else {
            return;
        };
        let now = now().min(there);
        if let Some(last) = last
            && now.saturating_sub(last) > DAY
        {
            // What the server answers to other questions doesn't hold this up.
            let noted = async {
                if now - last > LONG {
                    crate::own::note_absence(&active.client, last).await?;
                }
                let mut away: Vec<(u64, u64)> = load(active, AWAY).await?;
                away.push((last, now));
                save(active, AWAY, &away).await
            };
            if let Err(error) = noted.await {
                return tracing::warn!("Couldn't keep how long this device was away: {error}");
            }
        }
        if last.is_none_or(|last| now.saturating_sub(last) > DAY / 24)
            && let Err(error) = save_one(active, LAST_ONLINE, &now).await
        {
            tracing::warn!("Couldn't keep that this device is online: {error}");
        }
        if let Err(error) = self.look_what_the_server_forgot(active).await {
            tracing::warn!(
                "It isn't known yet what the server has kept, it's asked again: {error}"
            );
        }
    }

    /// The server could tell a time that goes on by less than a day with each connection, until it's today again. So
    /// for asking the other devices it's enough if one of the clocks says that it was long. That shows nothing and
    /// costs them an answer.
    async fn ask_if_either_says_so(&self, active: &Active, last: Option<u64>, now: (u64, u64)) {
        let store = active.client.state_store();
        let Ok(before) = store.get_custom_value(LAST_BY_BOTH).await else {
            return tracing::warn!("When this device was online last can't be read now");
        };
        let before = before.and_then(|one| serde_json::from_slice::<(u64, u64)>(&one).ok());
        if let Some(since) = long_ago(before, now) {
            let since = last.map_or(since, |last| last.min(since));
            let noted = async {
                crate::own::note_absence(&active.client, since).await?;
                if before.is_some_and(|before| for_long(before, now)) {
                    save_one(active, LAST_LONG, &now.0.max(now.1)).await?;
                }
                Ok::<_, Error>(())
            };
            if let Err(error) = noted.await {
                return tracing::warn!("The other devices are asked later: {error}");
            }
        }
        // It hasn't told the time since the start.
        let now = match before {
            Some((_, there)) => (now.0, now.1.max(there)),
            None => now,
        };
        let is_old = |(here, there): (u64, u64)| {
            now.0.abs_diff(here) > DAY / 24 || now.1.abs_diff(there) > DAY / 24
        };
        if before.is_none_or(is_old)
            && let Err(error) = save_one(active, LAST_BY_BOTH, &now).await
        {
            tracing::warn!("Couldn't keep that this device is online: {error}");
        }
    }

    async fn look_what_the_server_forgot(&self, active: &Active) -> Result<()> {
        let away: Vec<(u64, u64)> = load(active, AWAY).await?;
        if away.is_empty() {
            return Ok(());
        }
        let days = self.server_keeps(active).await?;
        let new = away
            .iter()
            .filter_map(|&(last, back)| absence(last, back, days?));
        let new: Vec<_> = new.collect();
        if !new.is_empty() {
            let mut all: Vec<Absence> = load(active, ABSENCES).await?;
            all.extend(
                new.iter()
                    .filter(|one| !all.contains(one))
                    .copied()
                    .collect::<Vec<_>>(),
            );
            save(active, ABSENCES, &all).await?;
            self.emit("account.absences", json!(all));
        }
        for one in new {
            // The others have been asked about the longer ones already.
            let away = away.iter().find(|(last, _)| *last == one.from);
            if away.is_some_and(|(last, back)| back - last <= LONG) {
                crate::own::note_absence(&active.client, one.from).await?;
            }
        }
        let store = active.client.state_store();
        store.remove_custom_value(AWAY).await?;
        Ok(())
    }

    pub(crate) async fn absences(&self, active: &Active) -> Vec<Absence> {
        load(active, ABSENCES).await.unwrap_or_default()
    }
}

async fn load<T: DeserializeOwned>(active: &Active, key: &[u8]) -> Result<Vec<T>> {
    let all = active.client.state_store().get_custom_value(key).await?;
    Ok(all
        .and_then(|all| serde_json::from_slice(&all).ok())
        .unwrap_or_default())
}

async fn save<T: Serialize>(active: &Active, key: &[u8], all: &[T]) -> Result<()> {
    save_one(active, key, &all[all.len().saturating_sub(MOST)..]).await
}

async fn save_one(active: &Active, key: &[u8], value: &(impl Serialize + ?Sized)) -> Result<()> {
    let value = serde_json::to_vec(value)?;
    let store = active.client.state_store();
    store.set_custom_value(key, value).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_that_was_wrong_for_a_while_is_no_absence() {
        let at = |here, there| (here * DAY, there * DAY);
        assert!(for_long(at(100, 100), at(109, 109)));
        assert!(!for_long(at(100, 100), at(105, 105)));
        // The battery was empty, and the clock began anew. Then it's right again.
        assert!(!for_long(at(100, 100), at(10, 101)));
        assert!(!for_long(at(10, 101), at(101, 101)));
        // The server can't say it alone either, and where it hasn't told the time the clock here counts.
        assert!(!for_long(at(100, 100), at(101, 200)));
        assert!(for_long((100 * DAY, 0), at(109, 109)));
    }

    #[test]
    fn only_what_the_server_has_forgotten_is_missing() {
        let now = 100 * DAY;
        assert_eq!(absence(now - 2 * DAY, now, 30), None);
        assert_eq!(absence(now - 30 * DAY, now, 30), None);
        assert_eq!(
            absence(now - 45 * DAY, now, 30),
            Some(Absence {
                from: now - 45 * DAY,
                to: now - 30 * DAY,
                days: 30
            })
        );
    }
}
