//! A clock that nobody can set, and that goes on while the device sleeps.
//!
//! [`std::time::Instant`] stands still then on phones and Macs, and whoever put the phone away during a wait came back
//! to all of it.

use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) struct Steady(#[cfg(unix)] Duration, #[cfg(not(unix))] std::time::Instant);

impl Steady {
    #[cfg(unix)]
    pub(crate) fn now() -> Self {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
        #[cfg(target_vendor = "apple")]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW;
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut at = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: it writes the time there, and nothing else. All of these systems have this clock.
        let at = unsafe {
            assert_eq!(libc::clock_gettime(CLOCK, at.as_mut_ptr()), 0);
            at.assume_init()
        };
        Self(Duration::new(at.tv_sec as u64, at.tv_nsec as u32))
    }

    #[cfg(not(unix))]
    pub(crate) fn now() -> Self {
        // It counts that on Windows.
        Self(std::time::Instant::now())
    }

    pub(crate) fn elapsed(self) -> Duration {
        #[cfg(unix)]
        {
            Self::now().0.saturating_sub(self.0)
        }
        #[cfg(not(unix))]
        {
            self.0.elapsed()
        }
    }

    #[cfg(test)]
    pub(crate) fn ago(time: Duration) -> Self {
        Self(Self::now().0 - time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_goes_on() {
        let began = Steady::now();
        std::thread::sleep(Duration::from_millis(30));
        assert!(began.elapsed() >= Duration::from_millis(30));
        assert!(Steady::ago(Duration::from_secs(5)).elapsed() >= Duration::from_secs(5));
    }
}
