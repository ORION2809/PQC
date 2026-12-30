//! Not part of the upstream SDK: how fast the sync loop may ask for news.
//!
//! The server answers as soon as there's something new, and the next request
//! goes out at once. So whoever shares a room with someone decides how often
//! their app wakes up: ten times a second, for as long as they like, only by
//! starting and stopping to type. Nobody would see it, but a phone couldn't
//! rest.
//!
//! Messages come as fast as ever. If they waited, more of them would come at
//! once than the server puts into one answer, and an open chat would lose its
//! place.

use std::time::Duration;

use matrix_sdk_common::sleep::sleep;
use ruma::time::Instant;

/// So many requests can follow each other without a pause.
const IN_A_ROW: f64 = 30.0;

/// And so many go out each second for as long as it lasts. More news comes
/// with each answer then, and none is lost.
const A_SECOND: f64 = 1.0;

pub(super) struct Pace {
    left: f64,
    last: Instant,
}

impl Pace {
    pub fn new() -> Self {
        Self { left: IN_A_ROW, last: Instant::now() }
    }

    /// Wait until the next request may go out.
    pub async fn wait(&mut self) {
        let pause = self.pause(Instant::now());

        if !pause.is_zero() {
            sleep(pause).await;
        }
    }

    /// The last request brought something that is worth it.
    pub fn give_back(&mut self) {
        self.left = (self.left + 1.0).min(IN_A_ROW);
    }

    /// How long the request has to wait. If it's given up meanwhile, it counts
    /// all the same.
    fn pause(&mut self, now: Instant) -> Duration {
        let rested = now.saturating_duration_since(self.last).as_secs_f64() * A_SECOND;
        self.last = now;
        // Those who are given up don't make the ones after them wait for longer and longer.
        self.left = (self.left + rested).min(IN_A_ROW).max(0.0) - 1.0;

        Duration::from_secs_f64((-self.left).max(0.0) / A_SECOND)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_many_quick_answers_slow_the_loop_down() {
        let start = Instant::now();
        let mut pace = Pace { left: IN_A_ROW, last: start };

        // A usual chat doesn't notice.
        assert!((0..30).all(|_| pace.pause(start).is_zero()));

        // Ten answers a second, for a minute.
        let mut now = start;
        let mut requests = 0;
        while now < start + Duration::from_secs(60) {
            now += pace.pause(now) + Duration::from_millis(100);
            requests += 1;
        }
        assert!((55..=70).contains(&requests), "{requests} requests in a minute");

        // Requests that are given up don't add up to a long pause.
        for _ in 0..100 {
            pace.pause(now);
        }
        assert!(pace.pause(now) <= Duration::from_secs(1));

        // Messages don't wait, however many there are.
        for _ in 0..100 {
            now += Duration::from_millis(100);
            pace.pause(now);
            pace.give_back();
        }
        assert!(pace.pause(now).is_zero());

        // After some rest everything is as before.
        now += Duration::from_secs(60);
        assert!((0..30).all(|_| pace.pause(now).is_zero()));
    }
}
