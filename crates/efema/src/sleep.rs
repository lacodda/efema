//! How long this device has been asleep.
//!
//! A phone sleeps with its connections open and wakes to ones the other side,
//! or the network between, may have given up on hours ago. Nothing in the
//! process says so: `Instant`, which timers and the connection pool go by,
//! stands still in sleep on Android, Linux, macOS and iOS. A connection last
//! used before a night looks a second old, and the first request of the
//! morning goes into it and waits.
//!
//! The system does keep a clock that runs on in sleep, beside the one that
//! stops. The difference between the two is the time slept - and unlike the
//! date on the wall, neither jumps when somebody sets the clock.

use std::time::Duration;

/// The least that is taken for a sleep. Shorter ones are not told from the
/// two clocks being read one after the other.
pub(crate) const NAP: Duration = Duration::from_secs(1);

/// The device's clocks, as far as sleep goes.
#[derive(Clone, Copy)]
pub(crate) struct Clock {
    asleep: fn() -> Duration,
    /// Whether `Instant` counts the time asleep by itself.
    counted: bool,
}

impl Clock {
    pub(crate) const DEVICE: Self = Self { asleep: device::asleep, counted: device::COUNTED };

    /// One whose device slept as long as `asleep` says, and whose `Instant`
    /// did not notice: a phone's.
    #[cfg(test)]
    pub(crate) const fn that_slept(asleep: fn() -> Duration) -> Self {
        Self { asleep, counted: false }
    }

    /// The time asleep since the device started. Only what it has grown by
    /// means anything.
    pub(crate) fn asleep(self) -> Duration {
        (self.asleep)()
    }

    /// Of [`asleep`](Self::asleep), what `Instant` has not counted.
    pub(crate) fn missed(self) -> Duration {
        if self.counted { Duration::ZERO } else { self.asleep() }
    }
}

#[cfg(any(target_os = "android", target_os = "linux", target_vendor = "apple"))]
mod device {
    use std::time::Duration;

    /// The clock that runs on in sleep, and the one `Instant` reads.
    #[cfg(not(target_vendor = "apple"))]
    const CLOCKS: (libc::clockid_t, libc::clockid_t) = (libc::CLOCK_BOOTTIME, libc::CLOCK_MONOTONIC);
    #[cfg(target_vendor = "apple")]
    const CLOCKS: (libc::clockid_t, libc::clockid_t) = (libc::CLOCK_MONOTONIC_RAW, libc::CLOCK_UPTIME_RAW);

    pub(super) const COUNTED: bool = false;

    pub(super) fn asleep() -> Duration {
        // The one that runs on is read first: what passes between the two
        // makes the sleep shorter, never one that was not.
        match (read(CLOCKS.0), read(CLOCKS.1)) {
            (Some(always), Some(awake)) => always.saturating_sub(awake),
            _ => Duration::ZERO,
        }
    }

    fn read(clock: libc::clockid_t) -> Option<Duration> {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `time` is a timespec of this function's own, written once.
        let read = unsafe { libc::clock_gettime(clock, &raw mut time) };
        (read == 0).then(|| Duration::new(time.tv_sec as u64, time.tv_nsec as u32))
    }
}

#[cfg(windows)]
mod device {
    use std::time::Duration;

    /// `Instant` is the performance counter here, which runs on in sleep.
    pub(super) const COUNTED: bool = true;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Milliseconds since the start, asleep or not.
        safe fn GetTickCount64() -> u64;
        /// Tenths of a microsecond since the start, awake.
        fn QueryUnbiasedInterruptTime(time: *mut u64) -> i32;
    }

    pub(super) fn asleep() -> Duration {
        let always = Duration::from_millis(GetTickCount64());
        let mut awake = 0;
        // SAFETY: `awake` is a number of this function's own, written once.
        let read = unsafe { QueryUnbiasedInterruptTime(&raw mut awake) };
        if read == 0 { Duration::ZERO } else { always.saturating_sub(Duration::from_nanos(awake.saturating_mul(100))) }
    }
}

#[cfg(not(any(target_os = "android", target_os = "linux", target_vendor = "apple", windows)))]
mod device {
    use std::time::Duration;

    pub(super) const COUNTED: bool = true;

    /// Not known here: such a device is taken for one that never sleeps.
    pub(super) fn asleep() -> Duration {
        Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// The clocks agree while the device is awake: were the wrong two read,
    /// the difference would grow by the time that passed.
    #[test]
    fn a_device_that_is_awake_has_not_slept() {
        let (before, started) = (Clock::DEVICE.asleep(), Instant::now());
        std::thread::sleep(NAP + Duration::from_millis(500));
        let grown = Clock::DEVICE.asleep().saturating_sub(before);
        assert!(grown < NAP / 2, "{grown:?} asleep in {:?}", started.elapsed());
    }
}
