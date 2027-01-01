//! What time it is at the homeserver.
//!
//! The clock of a device can be wrong by minutes or, with the wrong time zone,
//! by hours. Whatever is compared with a time that the server or another device
//! wrote has to take that into account. Every answer of the server says when it
//! was written.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use http::{HeaderMap, header};

/// Nothing is known yet.
const UNKNOWN: i64 = i64::MIN;
/// Milliseconds that the server is ahead of this device.
static AHEAD: AtomicI64 = AtomicI64::new(UNKNOWN);

/// The least and the most that the server can be ahead, by all that it said.
///
/// It tells the time in whole seconds, so one answer alone is up to half a second
/// off, and the next one is off by something else. What we sent would stand
/// before or behind what others wrote in that time, as chance has it. But each
/// answer leaves only a part of the second, and what fits all of them is right to
/// a few milliseconds.
static BETWEEN: Mutex<Option<(i64, i64)>> = Mutex::new(None);

/// When the server said so, by both clocks of this device.
static HEARD: Mutex<Option<(SystemTime, Instant)>> = Mutex::new(None);

/// The time that the server told last, in milliseconds since 1970, and when that was. However often
/// the clock of this device is set, that stays.
pub fn last_told() -> Option<(u64, Instant)> {
    *TOLD.lock().unwrap_or_else(|broken| broken.into_inner())
}
static TOLD: Mutex<Option<(u64, Instant)>> = Mutex::new(None);

/// Whether the clock of this device just went on since the server last told the
/// time. Not if someone set it, or if the device slept meanwhile.
pub fn ran_on_since() -> bool {
    let heard = *HEARD.lock().unwrap_or_else(|broken| broken.into_inner());
    heard.is_some_and(|(shown, at)| ran_on(shown, at.elapsed(), SystemTime::now()))
}

fn ran_on(shown: SystemTime, passed: Duration, now: SystemTime) -> bool {
    const A_LITTLE: Duration = Duration::from_secs(5 * 60);
    let expected = shown + passed;
    now.duration_since(expected).unwrap_or_else(|earlier| earlier.duration()) < A_LITTLE
}

/// What still fits, now that this was heard too. The clocks don't run at quite the
/// same speed, and someone can set one of them: then nothing fits any more, and
/// only the newest answer counts.
fn narrowed(before: Option<(i64, i64)>, now: (i64, i64)) -> (i64, i64) {
    match before {
        Some((least, most)) if least.max(now.0) <= most.min(now.1) => {
            (least.max(now.0), most.min(now.1))
        }
        _ => now,
    }
}

/// Milliseconds that the server is ahead of this device, to about a second.
/// Nothing before the first answer.
pub fn ahead() -> Option<i64> {
    Some(AHEAD.load(Ordering::Relaxed)).filter(|ahead| *ahead != UNKNOWN)
}

/// What the server writes on an event that it gets now, as far as this device
/// can tell. A difference that no time zone explains isn't believed.
pub(crate) fn there() -> ruma::MilliSecondsSinceUnixEpoch {
    there_at(ruma::MilliSecondsSinceUnixEpoch::now())
}

/// The same for a time that this device wrote down.
pub(crate) fn there_at(
    here: ruma::MilliSecondsSinceUnixEpoch,
) -> ruma::MilliSecondsSinceUnixEpoch {
    use ruma::{MilliSecondsSinceUnixEpoch, UInt};
    const TOO_FAR: u64 = 26 * 60 * 60 * 1000;
    let ahead = ahead().filter(|ahead| ahead.unsigned_abs() <= TOO_FAR).unwrap_or(0);
    let there = u64::from(here.get()).saturating_add_signed(ahead);
    UInt::new(there).map_or(here, MilliSecondsSinceUnixEpoch)
}

/// The same if the server told the time since this device started, and its
/// clock just went on since.
#[cfg(feature = "post-quantum")]
pub(crate) fn there_for_sure() -> Option<ruma::MilliSecondsSinceUnixEpoch> {
    const TOO_FAR: u64 = 26 * 60 * 60 * 1000;
    ahead().filter(|ahead| ahead.unsigned_abs() <= TOO_FAR && ran_on_since()).map(|_| there())
}

/// Start with what was known the last time, until the server answers.
pub fn start_with(ahead: i64) {
    if AHEAD.compare_exchange(UNKNOWN, ahead, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        tell_the_crypto(ahead);
    }
}

/// Tests write events a millisecond apart, on a server that has the clock of this
/// device but tells only its seconds. From here on it isn't asked any more.
#[cfg(feature = "testing")]
pub fn is_the_same_for_tests() {
    THE_SAME.store(true, Ordering::Relaxed);
    AHEAD.store(0, Ordering::Relaxed);
}
#[cfg(feature = "testing")]
static THE_SAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Look at the time in an answer that took this long.
///
/// A server can write the time when it begins to answer, and a request for news
/// is held for half a minute. So only quick answers count.
pub(crate) fn heard(headers: &HeaderMap, took: Duration) {
    #[cfg(feature = "testing")]
    if THE_SAME.load(Ordering::Relaxed) {
        return;
    }
    if took > Duration::from_secs(2) || headers.contains_key(header::AGE) {
        return;
    }
    let date = headers.get(header::DATE).and_then(|date| date.to_str().ok());
    let Some(there) = date.and_then(|date| httpdate::parse_http_date(date).ok()) else { return };
    let millis = |time: SystemTime| {
        time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
    };
    let now = SystemTime::now();
    *TOLD.lock().unwrap_or_else(|broken| broken.into_inner()) =
        Some((millis(there).max(0) as u64, Instant::now()));
    // It comes in whole seconds, and was written between the question and now.
    let (there, here) = (millis(there), millis(now));
    let heard = (there - here, there + 1000 - (here - took.as_millis() as i64));
    let ahead = {
        let mut between = BETWEEN.lock().unwrap_or_else(|broken| broken.into_inner());
        let (least, most) = narrowed(*between, heard);
        *between = Some((least, most));
        *HEARD.lock().unwrap_or_else(|broken| broken.into_inner()) = Some((now, Instant::now()));
        let ahead = (least + most) / 2;
        AHEAD.store(ahead, Ordering::Relaxed);
        ahead
    };
    tell_the_crypto(ahead);
}

/// It compares the time in requests of other devices too, and can't ask us.
fn tell_the_crypto(_ahead: i64) {
    #[cfg(feature = "e2e-encryption")]
    matrix_sdk_base::crypto::set_server_ahead(_ahead);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_quick_answers_tell_the_time() {
        let answer = |at: SystemTime| {
            let mut headers = HeaderMap::new();
            headers.insert(header::DATE, httpdate::fmt_http_date(at).parse().unwrap());
            headers
        };
        let hour = Duration::from_secs(60 * 60);
        // Other tests hear answers with the right time at the same moment.
        let about = |ahead: i64| {
            let near = |now: Option<i64>| now.is_some_and(|now| (now - ahead).abs() < 3_000);
            near(ahead_after(&answer, ahead))
        };
        fn ahead_after(answer: &dyn Fn(SystemTime) -> HeaderMap, ahead: i64) -> Option<i64> {
            let offset = Duration::from_millis(ahead.unsigned_abs());
            let now = SystemTime::now();
            let there = if ahead < 0 { now - offset } else { now + offset };
            heard(&answer(there), Duration::from_millis(100));
            super::ahead()
        }
        assert!((0..20).any(|_| about(3_600_000)));
        assert!((0..20).any(|_| about(-3_600_000)));
        // One that was held back says nothing about now.
        heard(&answer(SystemTime::now() + hour * 5), Duration::from_secs(30));
        assert!(ahead().unwrap() < 4 * 3_600_000);
        heard(&HeaderMap::new(), Duration::ZERO);
        // What was known before doesn't count any more.
        start_with(5 * 3_600_000);
        assert!(ahead().unwrap() < 4 * 3_600_000);
        assert!(ran_on_since());
    }

    #[test]
    fn test_many_answers_tell_the_time_better_than_one() {
        // The server is 12,345 ms ahead, and says whole seconds. Each answer takes 40 ms.
        let said = |here: i64| {
            let there = (here - 20 + 12_345) / 1000 * 1000;
            (there - here, there + 1000 - (here - 40))
        };
        let mut between = None;
        for turn in 0..60 {
            let (least, most) = narrowed(between, said(1_000_000 + turn * 777));
            assert!(least <= 12_345 && 12_345 <= most);
            between = Some((least, most));
        }
        let (least, most) = between.unwrap();
        assert!(((least + most) / 2 - 12_345).abs() <= 40, "{least} to {most}");
        // Somebody set the clock of this device: what was known before doesn't fit.
        assert_eq!(narrowed(between, (-5_000, -3_960)), (-5_000, -3_960));
    }

    #[test]
    fn test_a_clock_that_was_set_did_not_run_on() {
        let (then, hour) = (SystemTime::now(), Duration::from_secs(60 * 60));
        assert!(ran_on(then, hour, then + hour));
        // It was set forward or back, or the device slept.
        assert!(!ran_on(then, hour, then + 200 * hour));
        assert!(!ran_on(then, hour, then - 2 * hour));
        assert!(!ran_on(then, Duration::ZERO, then + hour));
    }
}
