//! What time it is.
//!
//! Someone's clock can be wrong by minutes, or by hours with the wrong time zone. Their phone
//! wouldn't ring then, and their disappearing messages would go at once or much too late.

use std::{
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use matrix_sdk::{Client, server_clock};
use tokio::sync::broadcast;

use crate::{Active, disappearing::now};

/// Clocks differ a little, and the server tells its time in whole seconds.
const A_LITTLE: i64 = 5_000;
/// No time zone is further away. A server that says so isn't believed.
const TOO_FAR: i64 = 26 * 60 * 60 * 1000;
const STORE_KEY: &[u8] = b"nacre.clock";

/// Milliseconds that the server's clock is ahead of the one here.
pub(crate) fn ahead() -> i64 {
    believed(server_clock::ahead())
}

fn believed(ahead: Option<i64>) -> i64 {
    ahead
        .filter(|ahead| (A_LITTLE..=TOO_FAR).contains(&ahead.abs()))
        .unwrap_or(0)
}

/// The time now by the server's clock, in milliseconds since 1970.
pub(crate) fn there() -> u64 {
    now().saturating_add_signed(ahead())
}

/// Whether this device's clock is wrong by days. Nothing that is worked out from it then holds.
pub(crate) fn is_far_off() -> bool {
    server_clock::ahead().is_some_and(|ahead| ahead.abs() > TOO_FAR)
}

/// The time by the server's clock for who is in a call and until when it rings. Nothing of that is signed or
/// lasts, so the server's word is good enough here also if this device's clock is wrong by days. Otherwise
/// everyone else would seem to have left the call long ago, and no call would ring.
pub(crate) fn in_calls() -> u64 {
    let told = server_clock::last_told().filter(|_| is_far_off());
    told.map_or_else(there, |told| at_least(Some(told)))
}

/// The same as [`there_at_least`].
pub(crate) fn in_calls_at_least() -> u64 {
    if is_far_off() {
        in_calls().max(latest())
    } else {
        there_at_least()
    }
}

/// A time by [`in_calls`] as the clock here shows it at that moment.
pub(crate) fn in_calls_here(at: u64) -> u64 {
    (now().saturating_add(at)).saturating_sub(in_calls())
}

/// The time by the server's clock, whatever this device's clock shows. Nothing if the server hasn't
/// told it since the start, or if this device slept or its clock was set after that. And nothing if the
/// server's clock is ahead by days: what is signed with such a time could never be taken back.
pub(crate) fn there_for_sure() -> Option<u64> {
    let ahead = surely(server_clock::ahead().filter(|_| server_clock::ran_on_since()))?;
    Some(now().saturating_add_signed(ahead))
}

/// The latest time that the server's clock showed, and when that was.
static LATEST: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
const LATEST_KEY: &[u8] = b"nacre.clock.latest";
/// It isn't written down more often.
const LATEST_EVERY: u64 = 5 * 60 * 1000;

/// The time by the server's clock, for what is over once and for all then. A server could set its clock back,
/// and what it kept for a day would be new again.
pub(crate) fn there_at_least() -> u64 {
    at_least(*LATEST.lock().expect("not poisoned")).max(there())
}

/// The latest time that the server has shown, and how long that has been. The clock here has no say in it.
pub(crate) fn latest() -> u64 {
    at_least(*LATEST.lock().expect("not poisoned"))
}

/// The time by the server's clock for when something came here, and up to when what others said isn't from days to
/// come. Not the clock here alone, if that is wrong by days.
pub(crate) fn heard_at() -> u64 {
    at_least(*LATEST.lock().expect("not poisoned")).max(to_sign())
}

fn at_least(latest: Option<(u64, Instant)>) -> u64 {
    // A device that sleeps may not count that time. Then this is a little too early.
    latest.map_or(0, |(latest, at)| {
        latest.saturating_add(at.elapsed().as_millis() as u64)
    })
}

/// Only what the server said itself, and how long that has been. What the clock here shows can be too
/// late by minutes, from one moment to the next, and then no call would ring any more.
fn told_for_sure() -> Option<u64> {
    surely(server_clock::ahead())?;
    Some(at_least(server_clock::last_told()))
}

fn note_latest(there: u64) -> u64 {
    let mut latest = LATEST.lock().expect("not poisoned");
    let newest = at_least(*latest).max(there);
    *latest = Some((newest, Instant::now()));
    newest
}

fn surely(ahead: Option<i64>) -> Option<i64> {
    ahead.filter(|ahead| *ahead <= TOO_FAR)
}

/// The time for something that this user signs. What seems to be from tomorrow counts for nobody, and this
/// device would take everyone else's words for older until then. So if the clock here is ahead of the
/// server's by days, the server's counts: the earlier one can only make the words count for less.
pub(crate) fn to_sign() -> u64 {
    signed_at(now(), server_clock::ahead())
}

fn signed_at(now: u64, ahead: Option<i64>) -> u64 {
    let ahead = match ahead {
        Some(days_behind) if days_behind < -TOO_FAR => days_behind,
        ahead => believed(ahead),
    };
    now.saturating_add_signed(ahead)
}

/// A time by the server's clock as the clock here shows it at that moment.
pub(crate) fn here(there: u64) -> u64 {
    there.saturating_add_signed(-ahead())
}

/// A time as the clock here showed it, by the server's clock.
pub(crate) fn at_the_server(here: u64) -> u64 {
    here.saturating_add_signed(ahead())
}

/// Without a connection the last known difference counts.
pub(crate) async fn start(client: &Client) {
    // That was another server's.
    *LATEST.lock().expect("not poisoned") = None;
    let saved = client.state_store().get_custom_value(STORE_KEY).await;
    if let Ok(Some(saved)) = saved
        && let Ok(saved) = serde_json::from_slice(&saved)
    {
        server_clock::start_with(saved);
    }
    let latest = client.state_store().get_custom_value(LATEST_KEY).await;
    if let Ok(Some(latest)) = latest
        && let Ok(latest) = serde_json::from_slice(&latest)
    {
        note_latest(latest);
    }
}

/// Told when the difference between the clocks is another one than before.
static SET: LazyLock<broadcast::Sender<()>> = LazyLock::new(|| broadcast::channel(4).0);

pub(crate) fn changes() -> broadcast::Receiver<()> {
    SET.subscribe()
}

pub(crate) fn watch(active: &Arc<Active>) {
    let client = active.client.clone();
    let weak = Arc::downgrade(active);
    active.spawn(async move {
        let mut saved = None;
        let mut used = ahead();
        let mut told = server_clock::ahead();
        let mut latest_saved = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if server_clock::last_told().is_some()
                && let Some(latest) = told_for_sure().map(note_latest)
                && latest.saturating_sub(latest_saved) >= LATEST_EVERY
            {
                let bytes = latest.to_string().into_bytes();
                let store = client.state_store();
                let kept = store.set_custom_value_no_read(LATEST_KEY, bytes).await;
                if kept.is_ok() {
                    latest_saved = latest;
                }
            }
            let now = believed(server_clock::ahead());
            // One that is off by days isn't used, but the times on the screen are other ones once it's right.
            let was = std::mem::replace(&mut told, server_clock::ahead());
            let corrected = was.unwrap_or(0).abs_diff(told.unwrap_or(0)) >= A_LITTLE as u64;
            if corrected || (used - now).abs() >= A_LITTLE {
                used = now;
                // What ends was reckoned with the other difference.
                if let Some(active) = weak.upgrade() {
                    active.reckon_endings_anew().await;
                }
                let _ = SET.send(());
            }
            if server_clock::ahead().is_none()
                || saved.is_some_and(|saved: i64| (saved - now).abs() < A_LITTLE)
            {
                continue;
            }
            let bytes = now.to_string().into_bytes();
            let kept = client
                .state_store()
                .set_custom_value_no_read(STORE_KEY, bytes)
                .await;
            if kept.is_ok() {
                saved = Some(now);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clock_that_is_really_wrong_counts() {
        assert_eq!(believed(None), 0);
        assert_eq!(believed(Some(1_200)), 0);
        assert_eq!(believed(Some(-70_000)), -70_000);
        assert_eq!(believed(Some(6 * 3_600_000)), 6 * 3_600_000);
        assert_eq!(believed(Some(i64::MAX)), 0);
        assert_eq!(believed(Some(-40 * 24 * 3_600_000)), 0);
    }

    #[test]
    fn a_server_that_is_years_ahead_doesnt_know_the_time() {
        assert_eq!(surely(Some(1_200)), Some(1_200));
        assert_eq!(surely(Some(-TOO_FAR * 30)), Some(-TOO_FAR * 30));
        assert_eq!(surely(Some(TOO_FAR + 1)), None);
    }

    #[test]
    fn the_time_doesnt_go_back() {
        assert_eq!(at_least(None), 0);
        let a_minute_ago = Instant::now() - Duration::from_secs(60);
        let latest = at_least(Some((1_000_000, a_minute_ago)));
        assert!((1_060_000..1_061_000).contains(&latest), "{latest}");
    }

    #[test]
    fn nothing_is_signed_for_next_month() {
        const DAY: i64 = 24 * 3_600_000;
        let now = 100 * DAY as u64;
        assert_eq!(signed_at(now, Some(-30 * DAY)), 70 * DAY as u64);
        assert_eq!(signed_at(now, Some(30 * DAY)), now);
        assert_eq!(signed_at(now, Some(DAY)), 101 * DAY as u64);
        assert_eq!(signed_at(now, None), now);
    }
}
