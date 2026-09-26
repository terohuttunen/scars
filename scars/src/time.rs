use crate::kernel::hal::{TICK_FREQ_HZ, clock_ticks};
use core::ops::{Add, AddAssign, Div, Mul, Sub, SubAssign};

#[cfg(feature = "execution-time")]
pub mod execution_time;

/// Ticks of `tick_hz` covering `units` of `1 / per_second` seconds,
/// rounded up to whole ticks and saturating at `u64::MAX`.
const fn ticks_from_units(units: u64, per_second: u64, tick_hz: u64) -> u64 {
    let ticks = (units as u128 * tick_hz as u128).div_ceil(per_second as u128);
    if ticks > u64::MAX as u128 {
        u64::MAX
    } else {
        ticks as u64
    }
}

/// Whole units of `1 / per_second` seconds in `ticks` of `tick_hz`,
/// rounded down and saturating at `u64::MAX`.
const fn units_from_ticks(ticks: u64, per_second: u64, tick_hz: u64) -> u64 {
    let units = ticks as u128 * per_second as u128 / tick_hz as u128;
    if units > u64::MAX as u128 {
        u64::MAX
    } else {
        units as u64
    }
}

/// A span of time in ticks of the kernel clock, `TICK_FREQ_HZ`. A
/// conversion from seconds, milliseconds, microseconds or nanoseconds
/// rounds up to whole ticks and saturates at [`Duration::MAX`]; a
/// conversion to them rounds down.
///
/// The arithmetic operators raise
/// [`RuntimeError::TimeOverflow`](crate::kernel::RuntimeError::TimeOverflow)
/// for a result outside `Duration`, a difference below zero included,
/// and for a division by zero. The `checked_*` and `saturating_*`
/// methods leave that case to the caller.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Hash, Debug)]
pub struct Duration {
    ticks: u64,
}

impl Duration {
    pub const SECOND: Duration = Duration::from_secs(1);
    /// One millisecond, rounded up to whole ticks. A multiple of it
    /// multiplies the rounding; [`from_millis`](Self::from_millis)
    /// rounds once.
    pub const MILLISECOND: Duration = Duration::from_millis(1);
    /// One microsecond, rounded up to whole ticks. A multiple of it
    /// multiplies the rounding; [`from_micros`](Self::from_micros)
    /// rounds once.
    pub const MICROSECOND: Duration = Duration::from_micros(1);
    pub const ZERO: Duration = Duration { ticks: 0 };
    pub const MAX: Duration = Duration { ticks: u64::MAX };

    pub const fn new(secs: u64, nanos: u32) -> Duration {
        Duration {
            ticks: ticks_from_units(secs, 1, TICK_FREQ_HZ).saturating_add(ticks_from_units(
                nanos as u64,
                1_000_000_000,
                TICK_FREQ_HZ,
            )),
        }
    }

    pub const fn from_secs(secs: u64) -> Duration {
        Duration {
            ticks: ticks_from_units(secs, 1, TICK_FREQ_HZ),
        }
    }

    pub const fn from_millis(millis: u64) -> Duration {
        Duration {
            ticks: ticks_from_units(millis, 1_000, TICK_FREQ_HZ),
        }
    }

    pub const fn from_micros(micros: u64) -> Duration {
        Duration {
            ticks: ticks_from_units(micros, 1_000_000, TICK_FREQ_HZ),
        }
    }

    pub const fn from_ticks(ticks: u64) -> Duration {
        Duration { ticks }
    }

    pub const fn as_ticks(&self) -> u64 {
        self.ticks
    }

    pub const fn is_zero(&self) -> bool {
        self.ticks == Duration::ZERO.ticks
    }

    pub const fn as_secs(&self) -> u64 {
        units_from_ticks(self.ticks, 1, TICK_FREQ_HZ)
    }

    pub const fn as_millis(&self) -> u64 {
        units_from_ticks(self.ticks, 1_000, TICK_FREQ_HZ)
    }

    pub const fn as_micros(&self) -> u64 {
        units_from_ticks(self.ticks, 1_000_000, TICK_FREQ_HZ)
    }

    pub const fn as_nanos(&self) -> u64 {
        units_from_ticks(self.ticks, 1_000_000_000, TICK_FREQ_HZ)
    }

    pub const fn saturating_add(self, rhs: Duration) -> Duration {
        Duration {
            ticks: self.ticks.saturating_add(rhs.ticks),
        }
    }

    pub const fn saturating_sub(self, rhs: Duration) -> Duration {
        Duration {
            ticks: self.ticks.saturating_sub(rhs.ticks),
        }
    }

    pub const fn checked_add(self, rhs: Duration) -> Option<Duration> {
        match self.ticks.checked_add(rhs.ticks) {
            Some(ticks) => Some(Duration { ticks }),
            None => None,
        }
    }

    pub const fn checked_sub(self, rhs: Duration) -> Option<Duration> {
        match self.ticks.checked_sub(rhs.ticks) {
            Some(ticks) => Some(Duration { ticks }),
            None => None,
        }
    }

    /// Whole number of times `rhs` fits in `self`.
    pub const fn div_duration(self, rhs: Duration) -> u64 {
        self.ticks / rhs.ticks
    }
}

/// `Some(ticks)` as a `Duration`; `None` raises `TimeOverflow`.
fn duration_or_overflow(ticks: Option<u64>) -> Duration {
    match ticks {
        Some(ticks) => Duration { ticks },
        None => crate::runtime_error!(RuntimeError::TimeOverflow),
    }
}

/// `Some(tick)` as an `Instant`; `None` raises `TimeOverflow`.
fn instant_or_overflow(tick: Option<u64>) -> Instant {
    match tick {
        Some(tick) => Instant { tick },
        None => crate::runtime_error!(RuntimeError::TimeOverflow),
    }
}

impl Mul<u32> for Duration {
    type Output = Duration;
    fn mul(self, rhs: u32) -> Duration {
        duration_or_overflow(self.ticks.checked_mul(rhs as u64))
    }
}

impl Mul<u64> for Duration {
    type Output = Duration;
    fn mul(self, rhs: u64) -> Duration {
        duration_or_overflow(self.ticks.checked_mul(rhs))
    }
}

impl Div<u32> for Duration {
    type Output = Duration;
    fn div(self, rhs: u32) -> Duration {
        duration_or_overflow(self.ticks.checked_div(rhs as u64))
    }
}

impl Div<u64> for Duration {
    type Output = Duration;
    fn div(self, rhs: u64) -> Duration {
        duration_or_overflow(self.ticks.checked_div(rhs))
    }
}

impl Add<Duration> for Duration {
    type Output = Duration;
    fn add(self, rhs: Duration) -> Duration {
        duration_or_overflow(self.ticks.checked_add(rhs.ticks))
    }
}

impl Sub<Duration> for Duration {
    type Output = Duration;
    fn sub(self, rhs: Duration) -> Duration {
        duration_or_overflow(self.ticks.checked_sub(rhs.ticks))
    }
}

impl AddAssign<Duration> for Duration {
    fn add_assign(&mut self, rhs: Duration) {
        *self = *self + rhs;
    }
}

impl SubAssign<Duration> for Duration {
    fn sub_assign(&mut self, rhs: Duration) {
        *self = *self - rhs;
    }
}

/// A point in time in ticks of the kernel clock since its epoch.
///
/// Adding or subtracting a `Duration` raises
/// [`RuntimeError::TimeOverflow`](crate::kernel::RuntimeError::TimeOverflow)
/// for a result outside the clock's range; `checked_add` and
/// `checked_sub` leave that case to the caller. The difference of two
/// instants saturates at zero when the subtrahend is the later.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Hash, Debug)]
pub struct Instant {
    pub(crate) tick: u64,
}

impl Instant {
    pub const ZERO: Instant = Instant { tick: 0 };
    pub fn now() -> Instant {
        Instant {
            tick: clock_ticks(),
        }
    }

    pub const fn from_ticks(tick: u64) -> Instant {
        Instant { tick }
    }

    pub const fn as_ticks(&self) -> u64 {
        self.tick
    }

    /// Returns the amount of time elapsed since this instant
    ///
    /// Returns a Duration of zero if current time is earlier than self.
    pub fn elapsed(&self) -> Duration {
        self.now_duration_since()
    }

    fn now_duration_since(&self) -> Duration {
        Duration {
            ticks: clock_ticks().saturating_sub(self.tick),
        }
    }

    /// Time elapsed from `earlier` to `self`, saturating at zero if `earlier`
    /// is later.
    pub const fn duration_since(&self, earlier: Instant) -> Duration {
        Duration {
            ticks: self.tick.saturating_sub(earlier.tick),
        }
    }

    pub const fn checked_add(&self, duration: Duration) -> Option<Instant> {
        match self.tick.checked_add(duration.ticks) {
            Some(tick) => Some(Instant { tick }),
            None => None,
        }
    }

    pub const fn checked_sub(&self, duration: Duration) -> Option<Instant> {
        match self.tick.checked_sub(duration.ticks) {
            Some(tick) => Some(Instant { tick }),
            None => None,
        }
    }
}

impl Add<Duration> for Instant {
    type Output = Instant;
    fn add(self, rhs: Duration) -> Instant {
        instant_or_overflow(self.tick.checked_add(rhs.ticks))
    }
}

impl Sub<Duration> for Instant {
    type Output = Instant;
    fn sub(self, rhs: Duration) -> Instant {
        instant_or_overflow(self.tick.checked_sub(rhs.ticks))
    }
}

impl Sub<Instant> for Instant {
    type Output = Duration;
    fn sub(self, rhs: Instant) -> Duration {
        Duration {
            ticks: self.tick.saturating_sub(rhs.tick),
        }
    }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, rhs: Duration) {
        *self = *self + rhs;
    }
}

impl SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, rhs: Duration) {
        *self = *self - rhs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tick rate that is not a multiple of 1 kHz or 1 MHz.
    const RTC_HZ: u64 = 32_768;

    #[test_case]
    fn units_round_up_to_whole_ticks() {
        assert_eq!(ticks_from_units(1, 1_000, RTC_HZ), 33);
        assert_eq!(ticks_from_units(100, 1_000, RTC_HZ), 3_277);
        assert_eq!(ticks_from_units(1, 1_000_000, RTC_HZ), 1);
        assert_eq!(ticks_from_units(0, 1_000_000, RTC_HZ), 0);
    }

    #[test_case]
    fn whole_seconds_convert_exactly() {
        assert_eq!(ticks_from_units(1_000, 1_000, RTC_HZ), RTC_HZ);
        assert_eq!(ticks_from_units(1_000_000, 1_000_000, RTC_HZ), RTC_HZ);
        assert_eq!(units_from_ticks(RTC_HZ, 1_000, RTC_HZ), 1_000);
        assert_eq!(
            units_from_ticks(RTC_HZ, 1_000_000_000, RTC_HZ),
            1_000_000_000
        );
    }

    #[test_case]
    fn ticks_round_down_to_whole_units() {
        assert_eq!(units_from_ticks(33, 1_000_000, RTC_HZ), 1_007);
        assert_eq!(units_from_ticks(32, 1_000, RTC_HZ), 0);
    }

    #[test_case]
    fn conversions_saturate() {
        assert_eq!(ticks_from_units(u64::MAX, 1, RTC_HZ), u64::MAX);
        assert_eq!(units_from_ticks(u64::MAX, 1_000_000_000, RTC_HZ), u64::MAX);
    }
}
