//! The kernel timer's tick rate and the check of a clock tree against
//! it. A khal takes its `TIMER_FREQ_HZ` from `SCARS_TIMER_FREQ_HZ` in the
//! build environment through [`parse_timer_freq_hz`], and divides the
//! kernel timer's input clock to it through [`timer_divider`], or
//! [`timer_prescaler`] for a prescaler that divides by powers of two, in
//! `init`, before the kernel starts.

use scars_fault::Fault;

/// The decimal number `text` spells, `_` separators allowed: a khal's
/// `TIMER_FREQ_HZ` from `SCARS_TIMER_FREQ_HZ`. Evaluated in a constant: a
/// character outside `0`-`9` and `_`, a value past `u64` or zero fails
/// the evaluation.
pub const fn parse_timer_freq_hz(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut value: u64 = 0;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;
        if byte == b'_' {
            continue;
        }
        assert!(
            byte.is_ascii_digit(),
            "SCARS_TIMER_FREQ_HZ is not a decimal number"
        );
        value = match value.checked_mul(10) {
            Some(value) => value,
            None => panic!("SCARS_TIMER_FREQ_HZ is past u64"),
        };
        value = match value.checked_add((byte - b'0') as u64) {
            Some(value) => value,
            None => panic!("SCARS_TIMER_FREQ_HZ is past u64"),
        };
    }
    assert!(value > 0, "SCARS_TIMER_FREQ_HZ is zero");
    value
}

/// A clock tree the kernel timer cannot run on.
#[derive(Fault)]
#[fault(domain = scars_fault::domain::CLOCK)]
#[repr(u16)]
pub enum ClockError {
    /// The kernel timer's input clock is not a multiple of the tick rate,
    /// or the divider is outside the timer's range `1..=max_divider`.
    #[fault(
        "Kernel timer clock {timer_clock} Hz does not divide to {tick_hz} Hz within a divider of {max_divider}"
    )]
    TimerClock {
        timer_clock: u64,
        tick_hz: u64,
        max_divider: u64,
    } = 1,
    /// The divider that takes the kernel timer's input clock to the tick
    /// rate is not a power of two, and the timer's prescaler divides by
    /// powers of two alone.
    #[fault(
        "Kernel timer clock {timer_clock} Hz divides to {tick_hz} Hz by {divider}, not a power of two"
    )]
    TimerPrescaler {
        timer_clock: u64,
        tick_hz: u64,
        divider: u64,
    } = 2,
}

/// The divider that takes `timer_clock` to `tick_hz`. Raises
/// [`ClockError::TimerClock`] unless the division is exact and the
/// divider is in `1..=max_divider`. The fault reports the caller's
/// location.
#[track_caller]
pub fn timer_divider(timer_clock: u64, tick_hz: u64, max_divider: u64) -> u64 {
    let divider = timer_clock / tick_hz;
    if timer_clock % tick_hz != 0 || !(1..=max_divider).contains(&divider) {
        scars_fault::fault!(ClockError::TimerClock {
            timer_clock,
            tick_hz,
            max_divider,
        });
    }
    divider
}

/// The exponent `p` that takes `timer_clock` to `tick_hz` as
/// `timer_clock / 2^p`, for a prescaler that divides by `2^p` with `p` up
/// to `max_exponent`. Raises [`ClockError::TimerClock`] unless the
/// division is exact and the divider is in `1..=2^max_exponent`, and
/// [`ClockError::TimerPrescaler`] when the divider is not a power of two.
/// The fault reports the caller's location.
#[track_caller]
pub fn timer_prescaler(timer_clock: u64, tick_hz: u64, max_exponent: u32) -> u32 {
    let divider = timer_divider(timer_clock, tick_hz, 1 << max_exponent);
    if !divider.is_power_of_two() {
        scars_fault::fault!(ClockError::TimerPrescaler {
            timer_clock,
            tick_hz,
            divider,
        });
    }
    divider.trailing_zeros()
}
