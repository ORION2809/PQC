//! What time it is.
//!
//! Someone's clock can be wrong by minutes, or by hours with the wrong time zone. Their phone
//! wouldn't ring then, and their disappearing messages would go at once or much too late.

use std::{
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use matrix_sdk::{Client, server_clock};
use serde::{Deserialize, Serialize};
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

/// The difference that has stood for a while, for what can't be undone. The server can change it from one answer to the
/// next.
pub(crate) fn usually_ahead() -> i64 {
    let usual = *USUAL.lock().expect("not poisoned");
    usual.map_or_else(ahead, |(usual, _)| {
        if usual.abs_diff(ahead()) > A_LOT {
            usual
        } else {
            ahead()
        }
    })
}

/// Another difference than the usual one.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Another {
    told: i64,
    /// For how long, before the app was opened this time, and since when.
    before: Duration,
    since: Instant,
}

impl Another {
    fn now(told: i64) -> Self {
        Self {
            told,
            before: Duration::ZERO,
            since: Instant::now(),
        }
    }

    fn lasts(&self) -> Duration {
        self.before + self.since.elapsed()
    }
}

/// That, and another one that is told now, if that's so.
static USUAL: Mutex<Option<(i64, Option<Another>)>> = Mutex::new(None);
const A_LOT: u64 = 60 * 60 * 1000;
const A_WHILE: Duration = Duration::from_secs(60 * 60);
/// That difference, and another one that is told, for how many milliseconds.
const USUAL_KEY: &[u8] = b"nacre.clock.usual";

/// Called every few seconds with what the server says, and by how much the clock here was set back.
///
/// The usual one stays as it is also while another one is close to it. The server could lead it anywhere otherwise, in
/// small steps.
fn usual(
    before: Option<(i64, Option<Another>)>,
    told: i64,
    set_back: i64,
) -> (i64, Option<Another>) {
    let Some((usual, another)) = before else {
        return (told, None);
    };
    // The clock here may have been right only after that, and going forward isn't told.
    let moved = usual.saturating_add(set_back);
    let usual = match moved.abs_diff(told) < usual.abs_diff(told) {
        true => moved,
        false => usual,
    };
    if usual.abs_diff(told) <= A_LOT {
        return (usual, None);
    }
    match another.filter(|another| another.told.abs_diff(told) <= A_LOT) {
        Some(another) if another.lasts() >= A_WHILE => (told, None),
        Some(another) => (usual, Some(another)),
        None => (usual, Some(Another::now(told))),
    }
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

/// The time for whether a ring is over. The server can keep one back and say later that it's earlier, but not by more
/// than about a day. The latest time that it has ever shown isn't taken as it is: it stays ahead for good if the
/// server's clock was ahead once, and no call would ring any more. A ring is good for less than a minute.
pub(crate) fn in_calls_at_least() -> u64 {
    for_rings(in_calls(), latest())
}

fn for_rings(told: u64, latest: u64) -> u64 {
    told.max(latest.saturating_sub(TOO_FAR as u64))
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
/// For how many milliseconds both clocks have said that this one is wrong.
const WRONG_KEY: &[u8] = b"nacre.clock.wrong";
/// It isn't written down more often.
const LATEST_EVERY: u64 = 5 * 60 * 1000;

/// The time by the server's clock, for what is over once and for all then. A server could set its clock back,
/// and what it kept for a day would be new again.
pub(crate) fn there_at_least() -> u64 {
    latest().max(there())
}

/// The latest time that the server has shown, and how long that has been. The clock here has no say in it.
pub(crate) fn latest() -> u64 {
    at_least(*LATEST.lock().expect("not poisoned"))
}

/// The time by the server's clock for when something came here, and up to when what others said isn't from days to
/// come. Not the clock here alone, if that is wrong by days.
pub(crate) fn heard_at() -> u64 {
    latest().max(to_sign())
}

/// For what is written down now and holds for days: by whichever clock is later. See [`surely_now`].
pub(crate) fn written_down() -> u64 {
    now().max(latest())
}

/// The time for whether something is over that was [`written_down`]: only if both clocks say so. A date that is set
/// here for a moment would end everything at once otherwise, and so would a server that begins with one from long ago.
pub(crate) fn surely_now() -> u64 {
    earlier(latest(), there_for_sure(), now())
}

fn earlier(latest: u64, sure: Option<u64>, now: u64) -> u64 {
    match latest.max(sure.unwrap_or(0)) {
        // It has never told the time.
        0 => now,
        there => now.min(there),
    }
}

/// A moment by both clocks, for how long ago it was. Each is only compared with itself, so one that is always wrong
/// by the same does no harm.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Moment {
    here: u64,
    /// Nothing if the server hasn't told the time yet.
    there: u64,
}

impl Moment {
    pub(crate) fn now() -> Self {
        Self {
            here: now(),
            there: there_for_sure().unwrap_or(0).max(latest()),
        }
    }

    /// For what was noted with one time only.
    pub(crate) fn of(time: u64) -> Self {
        Self {
            here: time,
            there: time,
        }
    }

    /// How long ago that is by the clock that says more. For what it's better to do too early than never.
    pub(crate) fn at_most(self, now: Self) -> u64 {
        now.here
            .saturating_sub(self.here)
            .max(self.there(now).unwrap_or(0))
    }

    /// The same by the one that says less, for what can't be taken back.
    pub(crate) fn at_least(self, now: Self) -> u64 {
        let here = now.here.saturating_sub(self.here);
        self.there(now).map_or(here, |there| there.min(here))
    }

    fn there(self, now: Self) -> Option<u64> {
        let both_known = self.there > 0 && now.there > 0;
        both_known.then(|| now.there.saturating_sub(self.there))
    }

    /// One that was ahead then, by years maybe, begins anew. Not if the server's time is known as well: this device's
    /// clock can be the wrong one right now.
    pub(crate) fn not_to_come(self, now: Self) -> Self {
        Self {
            here: match self.there(now) {
                Some(_) => self.here,
                None => self.here.min(now.here),
            },
            there: match (self.there, now.there) {
                (0, there) => there,
                (before, 0) => before,
                (before, there) => before.min(there),
            },
        }
    }
}

/// Up to when what others say isn't from days to come. If this device's clock is ahead, more is believed for now.
/// Once it's right, what was believed then counts as not said, see [`is_to_come`].
pub(crate) fn words_until() -> u64 {
    there().max(latest())
}

/// Whether somebody said that with a clock that was ahead by days, and this device believed it with one of the
/// same kind. Nothing that comes later would count otherwise.
pub(crate) fn is_to_come(at: u64) -> bool {
    at > words_until().saturating_add(10 * 60 * 1000)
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
    let told = at_least(server_clock::last_told());
    let latest = latest();
    if was_set_back(now(), latest) {
        // Whoever holds the device could stop the time with that. The server could make it run then, but by no
        // more than this with each start.
        let mut first = AT_START.lock().expect("not poisoned");
        if *first == 0 {
            *first = latest;
        }
        return Some(told).filter(|told| *told <= first.saturating_add(A_MONTH));
    }
    surely(server_clock::ahead())?;
    // The two are written one after the other, and an answer from years ahead can come in between.
    Some(told).filter(|told| *told <= now() + TOO_FAR as u64 + 60_000)
}

const A_MONTH: u64 = 31 * 24 * 60 * 60 * 1000;
/// The latest time that was known when the app started.
static AT_START: Mutex<u64> = Mutex::new(0);

/// Whether this device's clock shows a time that was over long ago. The server alone can't bring that about: no
/// time is believed that is later by so much, see [`told_for_sure`].
fn was_set_back(now: u64, latest: u64) -> bool {
    now.saturating_add(TOO_FAR as u64 + A_DAY) < latest
}

const A_DAY: u64 = 24 * 60 * 60 * 1000;

/// Whether the latest time is wrong by both clocks: the server showed one that was ahead. Nothing would ring any more, and
/// what disappears would go at once.
fn is_wrong(latest: u64, there: u64, now: u64) -> bool {
    there > 0 && latest > now.max(there).saturating_add(TOO_FAR as u64)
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
    not_long_ago(signed_at(now(), server_clock::ahead()), now(), latest())
}

/// The server can't have something signed as if it were from last year, or somebody who is let in now would seem to have
/// been there for long. Nor does the latest time that it has shown make it later than the clock here says.
fn not_long_ago(time: u64, now: u64, latest: u64) -> u64 {
    time.max(latest.saturating_sub(TOO_FAR as u64).min(now))
}

/// From when on a later word counts. The server can't make that tomorrow with one false time.
pub(crate) fn to_sign_at_most() -> u64 {
    to_sign().min(now().saturating_add_signed(usually_ahead()))
}

/// When somebody is let in or taken out. It can't be known better.
pub(crate) fn of_who_is_in() -> u64 {
    there_for_sure().map_or_else(to_sign, |there| not_long_ago(there, now(), latest()))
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
    *USUAL.lock().expect("not poisoned") = None;
    *AT_START.lock().expect("not poisoned") = 0;
    let saved = client.state_store().get_custom_value(STORE_KEY).await;
    if let Ok(Some(saved)) = saved
        && let Ok(saved) = serde_json::from_slice(&saved)
    {
        server_clock::start_with(saved);
        *USUAL.lock().expect("not poisoned") = Some((saved, None));
    }
    // What the server told last counts only once it has said so for an hour, also if the app was closed meanwhile.
    let usual = client.state_store().get_custom_value(USUAL_KEY).await;
    if let Ok(Some(usual)) = usual
        && let Ok((usual, another)) = serde_json::from_slice::<(i64, serde_json::Value)>(&usual)
    {
        // An earlier version wrote only for how long it has been another one.
        let another = serde_json::from_value::<(i64, u64)>(another).ok();
        let another = another.map(|(told, so_long)| Another {
            before: Duration::from_millis(so_long),
            ..Another::now(told)
        });
        *USUAL.lock().expect("not poisoned") = Some((usual, another));
    }
    let latest = client.state_store().get_custom_value(LATEST_KEY).await;
    if let Ok(Some(latest)) = latest
        && let Ok(latest) = serde_json::from_slice(&latest)
    {
        *AT_START.lock().expect("not poisoned") = note_latest(latest);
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
        let mut usual_saved = None;
        let mut used = ahead();
        let mut told = server_clock::ahead();
        let mut latest_saved = 0;
        let wrong = client.state_store().get_custom_value(WRONG_KEY).await;
        let wrong = wrong.ok().flatten();
        let mut wrong: u64 = wrong
            .and_then(|wrong| serde_json::from_slice(&wrong).ok())
            .unwrap_or(0);
        let mut before = (crate::disappearing::now(), Instant::now());
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let after = (crate::disappearing::now(), Instant::now());
            let ran = after.1.duration_since(before.1);
            let set_back = set_back(before.0, after.0, ran);
            before = after;
            if let Some(told) = server_clock::last_told() {
                let there = at_least(Some(told));
                let was = wrong;
                wrong = match is_wrong(latest(), there, after.0) {
                    true => wrong + ran.as_millis().min(60_000) as u64,
                    false => 0,
                };
                if wrong >= A_WHILE.as_millis() as u64 {
                    *LATEST.lock().expect("not poisoned") = Some((there, Instant::now()));
                    *AT_START.lock().expect("not poisoned") = 0;
                    (wrong, latest_saved) = (0, 0);
                }
                if wrong / LATEST_EVERY != was / LATEST_EVERY || (wrong == 0) != (was == 0) {
                    let bytes = wrong.to_string().into_bytes();
                    let store = client.state_store();
                    let _ = store.set_custom_value_no_read(WRONG_KEY, bytes).await;
                }
            }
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
            if server_clock::ahead().is_some() {
                let mut all = USUAL.lock().expect("not poisoned");
                *all = Some(usual(*all, now, set_back));
            }
            let usual = *USUAL.lock().expect("not poisoned");
            // In steps, so that it isn't written each time.
            let usual = usual.map(|(usual, another)| {
                let steps = |another: Another| another.lasts().as_secs() / 30 * 30_000;
                (usual, another.map(|another| (another.told, steps(another))))
            });
            if let Some(usual) = usual.filter(|usual| usual_saved != Some(*usual)) {
                let bytes = serde_json::to_vec(&usual).unwrap_or_default();
                let store = client.state_store();
                if store
                    .set_custom_value_no_read(USUAL_KEY, bytes)
                    .await
                    .is_ok()
                {
                    usual_saved = Some(usual);
                }
            }
            // One that is off by days isn't used, but the times on the screen are other ones once it's right.
            let was = std::mem::replace(&mut told, server_clock::ahead());
            let corrected = was.unwrap_or(0).abs_diff(told.unwrap_or(0)) >= A_LITTLE as u64;
            if corrected || (used - now).abs() >= A_LITTLE || set_back > 0 {
                used = now;
                // What ends was reckoned with the other difference.
                if let Some(active) = weak.upgrade() {
                    active.reckon_endings_anew(set_back).await;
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

/// By how much the clock here was set back in that time. If it's ahead, the device may just have slept.
fn set_back(before: u64, after: u64, ran: Duration) -> i64 {
    let should = before.saturating_add(ran.as_millis() as u64);
    let by = should.saturating_sub(after) as i64;
    if by >= A_LITTLE { by } else { 0 }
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
    fn what_cant_be_taken_back_goes_by_the_clock_that_says_less() {
        let (then, now) = (
            Moment {
                here: 100,
                there: 100,
            },
            Moment {
                here: 1_100,
                there: 600,
            },
        );
        assert_eq!((then.at_most(now), then.at_least(now)), (1_000, 500));
        let gap = TOO_FAR as u64 + A_DAY;
        assert!(was_set_back(1_000, 1_000 + gap + 1));
        assert!(!was_set_back(1_000, 1_000 + gap));
    }

    #[test]
    fn a_server_that_is_years_ahead_doesnt_know_the_time() {
        assert_eq!(surely(Some(1_200)), Some(1_200));
        assert_eq!(surely(Some(-TOO_FAR * 30)), Some(-TOO_FAR * 30));
        assert_eq!(surely(Some(TOO_FAR + 1)), None);
    }

    #[test]
    fn a_date_that_is_set_for_a_moment_ends_nothing() {
        let (day, real) = (24 * 3_600_000, 20_000 * 24 * 3_600_000);
        let wrong = real + 400 * day;
        // Before the server ever said anything, there's only the clock here.
        assert_eq!(earlier(0, None, real), real);
        assert_eq!(earlier(real, None, wrong), real);
        assert_eq!(earlier(real, Some(real + 5), wrong), real + 5);
        assert_eq!(earlier(real, Some(real + 5), 7), 7);
        // A server that begins with a time from long ago.
        assert_eq!(earlier(5 * day, Some(5 * day), real), 5 * day);
        assert_eq!(earlier(real, Some(real - 30 * day), real), real);
    }

    #[test]
    fn a_server_cant_change_the_time_from_one_answer_to_the_next() {
        let hour = 3_600_000;
        assert_eq!(usual(None, 5 * hour, 0), (5 * hour, None));
        assert_eq!(usual(Some((0, None)), 70_000, 0), (0, None));
        let (stays, another) = usual(Some((0, None)), 20 * hour, 0);
        assert!(stays == 0 && another.is_some());
        let long = another.map(|another| Another {
            before: A_WHILE,
            ..another
        });
        assert_eq!(usual(Some((0, long)), 20 * hour, 0), (20 * hour, None));
        // Not yet another one again.
        assert_eq!(usual(Some((0, long)), 10 * hour, 0).0, 0);
        // Set forward and back again and again.
        assert_eq!(usual(Some((0, None)), 0, 50 * 60_000), (0, None));
        // Nor does it get there in small steps.
        let mut now = Some((0, None));
        for step in 1..50 {
            now = Some(usual(now, step * hour / 2, 0));
        }
        assert_eq!(now.unwrap().0, 0);
        // The user set the clock here back by five hours.
        assert_eq!(usual(Some((0, None)), 5 * hour, 5 * hour), (5 * hour, None));
    }

    #[test]
    fn a_device_that_slept_didnt_set_its_clock() {
        let ran = Duration::from_secs(5);
        assert_eq!(set_back(100_000, 105_200, ran), 0);
        assert_eq!(set_back(100_000, 9_000_000, ran), 0);
        assert_eq!(set_back(9_000_000, 4_005_000, ran), 5_000_000);
    }

    #[test]
    fn the_time_doesnt_go_back() {
        assert_eq!(at_least(None), 0);
        let a_minute_ago = Instant::now() - Duration::from_secs(60);
        let latest = at_least(Some((1_000_000, a_minute_ago)));
        assert!((1_060_000..1_061_000).contains(&latest), "{latest}");
    }

    #[test]
    fn a_call_rings_although_the_servers_clock_was_ahead_once() {
        let (hour, now) = (3_600_000, 20_000 * 24 * 3_600_000);
        assert_eq!(for_rings(now, now + 20 * hour), now);
        // A ring from two days ago, and a server that says it was just now.
        assert!(for_rings(now - 48 * hour, now) > now - 48 * hour + 45_000);
    }

    #[test]
    fn a_server_cant_have_something_signed_as_if_it_were_from_last_year() {
        let (day, now) = (A_DAY, 20_000 * A_DAY);
        let floor = now - TOO_FAR as u64;
        assert_eq!(not_long_ago(now - 365 * day, now, now), floor);
        assert_eq!(not_long_ago(now - 60_000, now, now), now - 60_000);
        // A latest time that was wrong makes nothing later than now.
        assert_eq!(not_long_ago(now - 60_000, now, now + 300 * day), now);
        assert_eq!(not_long_ago(now, now, 0), now);
    }

    #[test]
    fn a_latest_time_that_both_clocks_contradict_is_wrong() {
        let (day, now) = (A_DAY, 20_000 * A_DAY);
        assert!(is_wrong(now + 30 * day, now, now));
        // Somebody has set the clock here back.
        assert!(!is_wrong(now, now, now - 30 * day));
        // Or the server's.
        assert!(!is_wrong(now, now - 30 * day, now));
        assert!(!is_wrong(now + day, now, now) && !is_wrong(now + 30 * day, 0, now));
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
