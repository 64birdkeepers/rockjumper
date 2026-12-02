// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The clocks the engine reads, and waiting on them.
//!
//! A monotonic clock for timers and pacing, and the wall clock for `Date.now()` and `Temporal.Now`.
//! `wasm32-unknown-unknown` has no clocks, so the host hands its own over with `set_clocks`, and
//! until then time is the engine's own, starting at the epoch and moving only by what the engine
//! waits.

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub use std::time::Instant;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub use bare::{Clocks, Instant, set_clocks};

/// The wall clock, nanoseconds since the Unix epoch.
///
/// Negative on a clock set before it, a wrong clock rather than a case to model.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[must_use]
pub(crate) fn wall_nanos() -> i128 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => since.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    }
}

/// The wall clock in whole milliseconds, toward zero on either side, `Date.now()`.
///
/// From the seconds and the part of a second, without a 128-bit division.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[must_use]
pub(crate) fn wall_millis() -> i64 {
    let millis = |span: std::time::Duration| {
        span.as_secs()
            .saturating_mul(1000)
            .saturating_add(u64::from(span.subsec_millis()))
    };
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => i64::try_from(millis(since)).unwrap_or(i64::MAX),
        Err(error) => i64::try_from(millis(error.duration())).map_or(i64::MIN, |back| -back),
    }
}

/// The monotonic clock in microseconds from the system's fixed point.
///
/// The clock a CPU profile's times are on (`host::profile::micros`), as `Instant` reads it.
#[cfg(unix)]
#[must_use]
pub(crate) fn ticks_micros() -> u64 {
    #[cfg(target_vendor = "apple")]
    let clock = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_vendor = "apple"))]
    let clock = libc::CLOCK_MONOTONIC;
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a record the call fills.
    if unsafe { libc::clock_gettime(clock, &raw mut now) } != 0 {
        return 0;
    }
    (now.tv_sec as u64)
        .saturating_mul(1_000_000)
        .saturating_add(now.tv_nsec as u64 / 1000)
}

/// The same on Windows, the performance counter, which `Instant` reads there.
#[cfg(windows)]
#[must_use]
pub(crate) fn ticks_micros() -> u64 {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    let (mut count, mut frequency) = (0i64, 0i64);
    // SAFETY: an integer the call fills.
    let counted = unsafe { QueryPerformanceCounter(&raw mut count) } != 0;
    // SAFETY: an integer the call fills.
    let rated = unsafe { QueryPerformanceFrequency(&raw mut frequency) } != 0;
    if !counted || !rated || frequency <= 0 {
        return 0;
    }
    (i128::from(count) * 1_000_000 / i128::from(frequency)) as u64
}

/// The same where the host hands the clock over, its own fixed point.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[must_use]
pub(crate) fn ticks_micros() -> u64 {
    u64::try_from(Instant::now().duration_since(Instant::ORIGIN).as_micros()).unwrap_or(u64::MAX)
}

/// Elsewhere (WASI) none, a profile's clock counts from its first reading.
#[cfg(not(any(unix, windows, all(target_family = "wasm", target_os = "unknown"))))]
#[must_use]
pub(crate) const fn ticks_micros() -> u64 {
    0
}

/// Waits `duration` on the monotonic clock.
///
/// On `wasm32-unknown-unknown`, moves the engine's own time on, or with host clocks returns to be
/// asked again.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn sleep(duration: std::time::Duration) {
    std::thread::sleep(duration);
}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub(crate) use bare::{sleep, wall_millis, wall_nanos};

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod bare {
    use std::ops::{Add, AddAssign, Sub, SubAssign};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    /// The clocks a host with no system hands the engine, as its page has.
    #[derive(Clone, Copy, Debug)]
    pub struct Clocks {
        /// Milliseconds from any fixed start, never going back, the browser's `performance.now()`.
        pub monotonic_millis: fn() -> f64,
        /// Milliseconds since the Unix epoch, the browser's `Date.now()`.
        pub wall_millis: fn() -> f64,
    }

    /// The host's clocks, once handed over.
    static CLOCKS: OnceLock<Clocks> = OnceLock::new();

    /// The engine's own time where the host gave no clock, the nanoseconds it has waited.
    static WAITED: AtomicU64 = AtomicU64::new(0);

    /// Hands the engine the host's clocks, for the process, before or after the first engine.
    ///
    /// From here on every reading is theirs. `false` where clocks were handed over already, which
    /// stay, an `Instant` read from one clock means nothing against another.
    pub fn set_clocks(clocks: Clocks) -> bool {
        CLOCKS.set(clocks).is_ok()
    }

    /// A reading in milliseconds as a span.
    ///
    /// Zero for one before zero or not a number, the longest span for one past it.
    fn span(millis: f64) -> Duration {
        Duration::try_from_secs_f64(millis.max(0.0) / 1000.0).unwrap_or(Duration::MAX)
    }

    fn monotonic() -> Duration {
        CLOCKS.get().map_or_else(
            || Duration::from_nanos(WAITED.load(Ordering::Relaxed)),
            |clocks| span((clocks.monotonic_millis)()),
        )
    }

    pub(crate) fn wall_nanos() -> i128 {
        CLOCKS.get().map_or_else(
            || i128::from(WAITED.load(Ordering::Relaxed)),
            |clocks| nanos((clocks.wall_millis)()),
        )
    }

    /// Whole milliseconds count exactly, since a double rounds today's nanoseconds to 256.
    fn nanos(millis: f64) -> i128 {
        let whole = millis.floor();
        i128::from(whole as i64) * 1_000_000 + ((millis - whole) * 1e6) as i128
    }

    /// The same in whole milliseconds, toward zero.
    pub(crate) fn wall_millis() -> i64 {
        CLOCKS.get().map_or_else(
            || (WAITED.load(Ordering::Relaxed) / 1_000_000) as i64,
            |clocks| (clocks.wall_millis)() as i64,
        )
    }

    pub(crate) fn sleep(duration: Duration) {
        if CLOCKS.get().is_none() {
            let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
            WAITED.update(Ordering::Relaxed, Ordering::Relaxed, |waited| {
                waited.saturating_add(nanos)
            });
        }
    }

    /// A reading of the monotonic clock, as std's `Instant` is elsewhere.
    ///
    /// Arithmetic past either end stops there rather than panicking.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Instant(Duration);

    impl Instant {
        /// The clock's own fixed point.
        pub(crate) const ORIGIN: Self = Self(Duration::ZERO);

        /// The clock now.
        #[must_use]
        pub fn now() -> Self {
            Self(monotonic())
        }

        /// The time from `earlier` to this one, zero where `earlier` is later.
        #[must_use]
        pub fn duration_since(&self, earlier: Self) -> Duration {
            self.0.saturating_sub(earlier.0)
        }

        /// The time from `earlier` to this one, zero where `earlier` is later.
        #[must_use]
        pub fn saturating_duration_since(&self, earlier: Self) -> Duration {
            self.duration_since(earlier)
        }

        /// The time from `earlier` to this one, `None` where `earlier` is later.
        #[must_use]
        pub fn checked_duration_since(&self, earlier: Self) -> Option<Duration> {
            self.0.checked_sub(earlier.0)
        }

        /// The time since this reading.
        #[must_use]
        pub fn elapsed(&self) -> Duration {
            Self::now().duration_since(*self)
        }

        /// This reading moved later by `duration`, `None` past the end of time.
        #[must_use]
        pub fn checked_add(&self, duration: Duration) -> Option<Self> {
            self.0.checked_add(duration).map(Self)
        }

        /// This reading moved earlier by `duration`, `None` before the clock's start.
        #[must_use]
        pub fn checked_sub(&self, duration: Duration) -> Option<Self> {
            self.0.checked_sub(duration).map(Self)
        }
    }

    impl Add<Duration> for Instant {
        type Output = Self;

        fn add(self, rhs: Duration) -> Self {
            Self(self.0.saturating_add(rhs))
        }
    }

    impl AddAssign<Duration> for Instant {
        fn add_assign(&mut self, rhs: Duration) {
            *self = *self + rhs;
        }
    }

    impl Sub<Duration> for Instant {
        type Output = Self;

        fn sub(self, rhs: Duration) -> Self {
            Self(self.0.saturating_sub(rhs))
        }
    }

    impl SubAssign<Duration> for Instant {
        fn sub_assign(&mut self, rhs: Duration) {
            *self = *self - rhs;
        }
    }

    impl Sub for Instant {
        type Output = Duration;

        fn sub(self, rhs: Self) -> Duration {
            self.duration_since(rhs)
        }
    }
}
