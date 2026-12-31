//! When this device was away for longer than the server keeps messages.
//!
//! What was written in the first part of such a time is gone from the server and never gets here.
//! The app can't know whether there was anything, but it can say where something may be missing. And the
//! user's other devices know what was deleted meanwhile, see `own.rs`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    Active, Engine, Error, Result,
    disappearing::{internal, now},
};

const LAST_ONLINE: &[u8] = b"nacre.last_online";
const ABSENCES: &[u8] = b"nacre.absences";
const DAY: u64 = 24 * 60 * 60 * 1000;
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

impl Engine {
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

    /// This device is online. To be called when it gets there, and now and then while it is.
    pub(crate) async fn note_online(&self, active: &Arc<Active>) {
        self.look_how_long(active).await;
        if let Err(error) = crate::own::ask_what_happened(&active.client).await {
            tracing::warn!("Couldn't ask what happened meanwhile, it's tried again: {error}");
        }
    }

    async fn look_how_long(&self, active: &Arc<Active>) {
        let store = active.client.state_store();
        let last = store.get_custom_value(LAST_ONLINE).await.ok().flatten();
        let last = last.and_then(|last| serde_json::from_slice::<u64>(&last).ok());
        // Both clocks have to say so. The one here can be set to any day for a moment, and the server
        // could explain with it why messages are missing.
        let Some(there) = crate::clock::there_for_sure() else {
            return;
        };
        let now = now().min(there);
        if let Some(last) = last
            && now.saturating_sub(last) > DAY
        {
            if now - last > LONG
                && let Err(error) = crate::own::note_absence(&active.client, last).await
            {
                return tracing::warn!("Nobody is asked what happened meanwhile: {error}");
            }
            // Without an answer it's asked again next time.
            let Ok(days) = self.server_keeps(active).await else {
                return;
            };
            if let Some(new) = days.and_then(|days| absence(last, now, days)) {
                // Asked again next time as well, or the earlier ones would go.
                let Ok(mut all) = known(active).await else {
                    return;
                };
                all.push(new);
                let first = all.len().saturating_sub(MOST);
                let all = serde_json::to_vec(&all[first..]).expect("plain data");
                if let Err(error) = store.set_custom_value(ABSENCES, all).await {
                    return tracing::warn!("Couldn't keep how long this device was away: {error}");
                }
                self.emit("account.absences", json!(self.absences(active).await));
                if let Err(error) = crate::own::note_absence(&active.client, last).await {
                    tracing::warn!("Nobody is asked what happened meanwhile: {error}");
                }
            }
        }
        if last.is_none_or(|last| now.saturating_sub(last) > DAY / 24) {
            let now = serde_json::to_vec(&now).expect("a number");
            if let Err(error) = store.set_custom_value(LAST_ONLINE, now).await {
                tracing::warn!("Couldn't keep that this device is online: {error}");
            }
        }
    }

    pub(crate) async fn absences(&self, active: &Active) -> Vec<Absence> {
        known(active).await.unwrap_or_default()
    }
}

async fn known(active: &Active) -> crate::Result<Vec<Absence>> {
    let store = active.client.state_store();
    let all = store.get_custom_value(ABSENCES).await?;
    Ok(all
        .and_then(|all| serde_json::from_slice(&all).ok())
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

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
