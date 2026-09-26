use crate::kernel::hal::{TICK_FREQ_HZ, clock_ticks};
use core::iter::Sum;
use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Sub, SubAssign};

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
/// A conversion from a float number of seconds, and a scaling by a
/// float, also rounds up to whole ticks.
///
/// The arithmetic operators, `Sum`, and the float conversions and
/// scalings raise
/// [`RuntimeError::TimeOverflow`](crate::kernel::RuntimeError::TimeOverflow)
/// for a result outside `Duration`, a difference below zero included,
/// for a division by zero, and for a negative or NaN float. The
/// `checked_*`, `saturating_*` and `try_*` methods leave that case to
/// the caller.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Hash, Debug, Default)]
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

    pub const fn from_nanos(nanos: u64) -> Duration {
        Duration {
            ticks: ticks_from_units(nanos, 1_000_000_000, TICK_FREQ_HZ),
        }
    }

    pub const fn from_nanos_u128(nanos: u128) -> Duration {
        let secs = nanos / 1_000_000_000;
        let fraction = nanos % 1_000_000_000;
        let whole = match secs.checked_mul(TICK_FREQ_HZ as u128) {
            Some(ticks) => ticks,
            None => u128::MAX,
        };
        let ticks = whole.saturating_add((fraction * TICK_FREQ_HZ as u128).div_ceil(1_000_000_000));
        Duration {
            ticks: if ticks > u64::MAX as u128 {
                u64::MAX
            } else {
                ticks as u64
            },
        }
    }

    pub const fn from_mins(mins: u64) -> Duration {
        Duration::from_secs(mins.saturating_mul(60))
    }

    pub const fn from_hours(hours: u64) -> Duration {
        Duration::from_secs(hours.saturating_mul(3_600))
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

    /// The part below a whole second, in whole milliseconds.
    pub const fn subsec_millis(&self) -> u32 {
        units_from_ticks(self.ticks % TICK_FREQ_HZ, 1_000, TICK_FREQ_HZ) as u32
    }

    /// The part below a whole second, in whole microseconds.
    pub const fn subsec_micros(&self) -> u32 {
        units_from_ticks(self.ticks % TICK_FREQ_HZ, 1_000_000, TICK_FREQ_HZ) as u32
    }

    /// The part below a whole second, in whole nanoseconds.
    pub const fn subsec_nanos(&self) -> u32 {
        units_from_ticks(self.ticks % TICK_FREQ_HZ, 1_000_000_000, TICK_FREQ_HZ) as u32
    }

    pub const fn as_secs_f64(&self) -> f64 {
        self.ticks as f64 / TICK_FREQ_HZ as f64
    }

    pub const fn as_secs_f32(&self) -> f32 {
        self.as_secs_f64() as f32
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

    pub const fn abs_diff(self, other: Duration) -> Duration {
        Duration {
            ticks: self.ticks.abs_diff(other.ticks),
        }
    }

    pub const fn checked_mul(self, rhs: u32) -> Option<Duration> {
        match self.ticks.checked_mul(rhs as u64) {
            Some(ticks) => Some(Duration { ticks }),
            None => None,
        }
    }

    pub const fn saturating_mul(self, rhs: u32) -> Duration {
        Duration {
            ticks: self.ticks.saturating_mul(rhs as u64),
        }
    }

    /// `None` for a zero `rhs`.
    pub const fn checked_div(self, rhs: u32) -> Option<Duration> {
        match self.ticks.checked_div(rhs as u64) {
            Some(ticks) => Some(Duration { ticks }),
            None => None,
        }
    }

    /// `secs` seconds, rounded up to whole ticks. `Err` for a negative
    /// value, NaN, or one past [`Duration::MAX`].
    pub fn try_from_secs_f64(secs: f64) -> Result<Duration, TryFromFloatSecsError> {
        try_from_ticks_f64(secs * TICK_FREQ_HZ as f64)
    }

    /// [`try_from_secs_f64`](Self::try_from_secs_f64) for an `f32`.
    pub fn try_from_secs_f32(secs: f32) -> Result<Duration, TryFromFloatSecsError> {
        Self::try_from_secs_f64(secs as f64)
    }

    /// `secs` seconds, rounded up to whole ticks. Raises `TimeOverflow`
    /// for a negative value, NaN, or one past [`Duration::MAX`].
    pub fn from_secs_f64(secs: f64) -> Duration {
        duration_from_ticks_f64(secs * TICK_FREQ_HZ as f64)
    }

    /// [`from_secs_f64`](Self::from_secs_f64) for an `f32`.
    pub fn from_secs_f32(secs: f32) -> Duration {
        Self::from_secs_f64(secs as f64)
    }

    /// The span scaled by `rhs`, rounded up to whole ticks. Raises
    /// `TimeOverflow` for a negative or NaN `rhs`, or a result past
    /// [`Duration::MAX`].
    pub fn mul_f64(self, rhs: f64) -> Duration {
        duration_from_ticks_f64(self.ticks as f64 * rhs)
    }

    /// [`mul_f64`](Self::mul_f64) for an `f32`.
    pub fn mul_f32(self, rhs: f32) -> Duration {
        self.mul_f64(rhs as f64)
    }

    /// The span divided by `rhs`, rounded up to whole ticks. Raises
    /// `TimeOverflow` for a zero, negative or NaN `rhs`, or a result past
    /// [`Duration::MAX`].
    pub fn div_f64(self, rhs: f64) -> Duration {
        duration_from_ticks_f64(self.ticks as f64 / rhs)
    }

    /// [`div_f64`](Self::div_f64) for an `f32`.
    pub fn div_f32(self, rhs: f32) -> Duration {
        self.div_f64(rhs as f64)
    }

    /// The ratio of `self` to `rhs`; infinite or NaN for a zero `rhs`.
    pub const fn div_duration_f64(self, rhs: Duration) -> f64 {
        self.ticks as f64 / rhs.ticks as f64
    }

    /// [`div_duration_f64`](Self::div_duration_f64) as an `f32`.
    pub const fn div_duration_f32(self, rhs: Duration) -> f32 {
        self.div_duration_f64(rhs) as f32
    }

    /// Whole number of times `rhs` fits in `self`.
    pub const fn div_duration(self, rhs: Duration) -> u64 {
        self.ticks / rhs.ticks
    }
}

/// `ticks` rounded up to whole ticks. `Err` for a negative value, NaN,
/// or one past `Duration::MAX`.
fn try_from_ticks_f64(ticks: f64) -> Result<Duration, TryFromFloatSecsError> {
    if ticks < 0.0 {
        return Err(TryFromFloatSecsError { negative: true });
    }
    // 2^64 is the least `f64` past `u64::MAX`; NaN fails the comparison.
    if !(ticks < 18_446_744_073_709_551_616.0) {
        return Err(TryFromFloatSecsError { negative: false });
    }
    let whole = ticks as u64;
    // Below 2^64, an `f64` with a fraction is below 2^53, so `whole + 1`
    // does not overflow and `whole as f64` is exact.
    let ticks = if (whole as f64) < ticks {
        whole + 1
    } else {
        whole
    };
    Ok(Duration { ticks })
}

/// [`try_from_ticks_f64`]'s `Ok`; its `Err` raises `TimeOverflow`.
fn duration_from_ticks_f64(ticks: f64) -> Duration {
    match try_from_ticks_f64(ticks) {
        Ok(duration) => duration,
        Err(_) => crate::runtime_error!(RuntimeError::TimeOverflow),
    }
}

/// Error of [`Duration::try_from_secs_f64`] and
/// [`Duration::try_from_secs_f32`]: the seconds are negative, NaN, or
/// past [`Duration::MAX`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TryFromFloatSecsError {
    /// `true` for a negative value; `false` for NaN or one past
    /// `Duration::MAX`.
    negative: bool,
}

impl core::fmt::Display for TryFromFloatSecsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.negative {
            "cannot convert float seconds to Duration: value is negative"
        } else {
            "cannot convert float seconds to Duration: value is either too big or NaN"
        })
    }
}

impl core::error::Error for TryFromFloatSecsError {}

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

impl Mul<Duration> for u32 {
    type Output = Duration;
    fn mul(self, rhs: Duration) -> Duration {
        rhs * self
    }
}

impl MulAssign<u32> for Duration {
    fn mul_assign(&mut self, rhs: u32) {
        *self = *self * rhs;
    }
}

impl DivAssign<u32> for Duration {
    fn div_assign(&mut self, rhs: u32) {
        *self = *self / rhs;
    }
}

impl Sum for Duration {
    fn sum<I: Iterator<Item = Duration>>(iter: I) -> Duration {
        iter.fold(Duration::ZERO, |sum, duration| sum + duration)
    }
}

impl<'a> Sum<&'a Duration> for Duration {
    fn sum<I: Iterator<Item = &'a Duration>>(iter: I) -> Duration {
        iter.fold(Duration::ZERO, |sum, duration| sum + *duration)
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

    /// Time elapsed from `earlier` to `self`; `None` if `earlier` is later.
    pub const fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> {
        match self.tick.checked_sub(earlier.tick) {
            Some(ticks) => Some(Duration { ticks }),
            None => None,
        }
    }

    /// Time elapsed from `earlier` to `self`, saturating at zero if `earlier`
    /// is later.
    pub const fn saturating_duration_since(&self, earlier: Instant) -> Duration {
        self.duration_since(earlier)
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

    // The test board's clock runs at 1 MHz, on which every span these
    // tests use converts exactly.

    #[test_case]
    fn the_unit_constructors_agree() {
        assert_eq!(Duration::from_nanos(1_000_000_000), Duration::from_secs(1));
        assert_eq!(
            Duration::from_nanos_u128(2_000_000_000),
            Duration::from_secs(2)
        );
        assert_eq!(Duration::from_nanos_u128(u128::MAX), Duration::MAX);
        assert_eq!(Duration::from_mins(2), Duration::from_secs(120));
        assert_eq!(Duration::from_hours(1), Duration::from_secs(3_600));
        assert_eq!(Duration::from_hours(u64::MAX), Duration::MAX);
        assert_eq!(Duration::default(), Duration::ZERO);
    }

    #[test_case]
    fn the_subsecond_parts_exclude_whole_seconds() {
        let span = Duration::new(3, 250_000_000);
        assert_eq!(span.as_secs(), 3);
        assert_eq!(span.subsec_millis(), 250);
        assert_eq!(span.subsec_micros(), 250_000);
        assert_eq!(span.subsec_nanos(), 250_000_000);
    }

    #[test_case]
    fn float_seconds_convert_both_ways() {
        assert_eq!(Duration::from_millis(1_500).as_secs_f64(), 1.5);
        assert_eq!(Duration::from_millis(1_500).as_secs_f32(), 1.5);
        assert_eq!(Duration::from_secs_f64(1.5), Duration::from_millis(1_500));
        assert_eq!(Duration::from_secs_f32(0.25), Duration::from_millis(250));
        // A span shorter than a tick rounds up to one tick.
        assert_eq!(Duration::from_secs_f64(1e-12), Duration::from_ticks(1));
        assert_eq!(Duration::try_from_secs_f64(-0.0), Ok(Duration::ZERO));
    }

    #[test_case]
    fn float_seconds_outside_the_range_are_errors() {
        assert!(Duration::try_from_secs_f64(-1.0).is_err());
        assert!(Duration::try_from_secs_f64(f64::NAN).is_err());
        assert!(Duration::try_from_secs_f64(f64::INFINITY).is_err());
        assert!(Duration::try_from_secs_f64(1e300).is_err());
        assert!(Duration::try_from_secs_f32(-1.0).is_err());
    }

    #[test_case]
    fn float_scaling_rounds_up_to_whole_ticks() {
        let two = Duration::from_secs(2);
        assert_eq!(two.mul_f64(0.25), Duration::from_millis(500));
        assert_eq!(two.mul_f32(0.25), Duration::from_millis(500));
        assert_eq!(two.div_f64(4.0), Duration::from_millis(500));
        assert_eq!(two.div_f32(4.0), Duration::from_millis(500));
        assert_eq!(
            Duration::from_ticks(1).mul_f64(0.5),
            Duration::from_ticks(1)
        );
        assert_eq!(Duration::from_secs(3).div_duration_f64(two), 1.5);
        assert_eq!(Duration::from_secs(3).div_duration_f32(two), 1.5);
    }

    #[test_case]
    fn checked_and_saturating_forms_report_the_range() {
        let one = Duration::from_ticks(1);
        let three = Duration::from_ticks(3);
        assert_eq!(one.abs_diff(three), Duration::from_ticks(2));
        assert_eq!(three.abs_diff(one), Duration::from_ticks(2));
        assert_eq!(three.checked_mul(2), Some(Duration::from_ticks(6)));
        assert_eq!(Duration::MAX.checked_mul(2), None);
        assert_eq!(Duration::MAX.saturating_mul(2), Duration::MAX);
        assert_eq!(three.checked_div(2), Some(one));
        assert_eq!(three.checked_div(0), None);
    }

    #[test_case]
    fn scalar_operators_and_sums() {
        let one = Duration::from_ticks(1);
        assert_eq!(3u32 * one, Duration::from_ticks(3));
        let mut span = one;
        span *= 6;
        assert_eq!(span, Duration::from_ticks(6));
        span /= 2;
        assert_eq!(span, Duration::from_ticks(3));
        let spans = [one, span, one];
        assert_eq!(spans.iter().sum::<Duration>(), Duration::from_ticks(5));
        assert_eq!(spans.into_iter().sum::<Duration>(), Duration::from_ticks(5));
    }

    #[test_case]
    fn instant_differences_report_a_later_subtrahend() {
        let early = Instant::from_ticks(10);
        let late = Instant::from_ticks(15);
        assert_eq!(
            late.checked_duration_since(early),
            Some(Duration::from_ticks(5))
        );
        assert_eq!(early.checked_duration_since(late), None);
        assert_eq!(early.saturating_duration_since(late), Duration::ZERO);
        assert_eq!(late.checked_sub(Duration::from_ticks(5)), Some(early));
        assert_eq!(early.checked_sub(Duration::from_ticks(11)), None);
    }
}
