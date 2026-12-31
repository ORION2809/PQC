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

/// When the server said so, by both clocks of this device.
static HEARD: Mutex<Option<(SystemTime, Instant)>> = Mutex::new(None);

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

/// Milliseconds that the server is ahead of this device, to about a second.
/// Nothing before the first answer.
pub fn ahead() -> Option<i64> {
    Some(AHEAD.load(Ordering::Relaxed)).filter(|ahead| *ahead != UNKNOWN)
}

/// What the server writes on an event that it gets now, as far as this device
/// can tell. A difference that no time zone explains isn't believed.
pub(crate) fn there() -> ruma::MilliSecondsSinceUnixEpoch {
    use ruma::{MilliSecondsSinceUnixEpoch, UInt};
    const TOO_FAR: u64 = 26 * 60 * 60 * 1000;
    let now = MilliSecondsSinceUnixEpoch::now();
    let ahead = ahead().filter(|ahead| ahead.unsigned_abs() <= TOO_FAR).unwrap_or(0);
    let there = u64::from(now.get()).saturating_add_signed(ahead);
    UInt::new(there).map_or(now, MilliSecondsSinceUnixEpoch)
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

/// Look at the time in an answer that took this long.
///
/// A server can write the time when it begins to answer, and a request for news
/// is held for half a minute. So only quick answers count.
pub(crate) fn heard(headers: &HeaderMap, took: Duration) {
    if took > Duration::from_secs(2) || headers.contains_key(header::AGE) {
        return;
    }
    let date = headers.get(header::DATE).and_then(|date| date.to_str().ok());
    let Some(there) = date.and_then(|date| httpdate::parse_http_date(date).ok()) else { return };
    let millis = |time: SystemTime| {
        time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
    };
    // It comes in whole seconds.
    let there = millis(there) + 500 + took.as_millis() as i64 / 2;
    let now = SystemTime::now();
    *HEARD.lock().unwrap_or_else(|broken| broken.into_inner()) = Some((now, Instant::now()));
    let ahead = there - millis(now);
    AHEAD.store(ahead, Ordering::Relaxed);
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
    fn test_a_clock_that_was_set_did_not_run_on() {
        let (then, hour) = (SystemTime::now(), Duration::from_secs(60 * 60));
        assert!(ran_on(then, hour, then + hour));
        // It was set forward or back, or the device slept.
        assert!(!ran_on(then, hour, then + 200 * hour));
        assert!(!ran_on(then, hour, then - 2 * hour));
        assert!(!ran_on(then, Duration::ZERO, then + hour));
    }
}
