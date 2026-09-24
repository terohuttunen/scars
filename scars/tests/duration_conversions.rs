//! Conversions between time units and ticks at the board's tick rate. A
//! span of units converts to the fewest whole ticks that cover it, and
//! ticks convert back to the whole units they cover. Holds at a rate
//! that is not a multiple of 1 kHz or 1 MHz, such as the E310x's
//! 32 768 Hz.
#![no_std]
#![no_main]

use scars::prelude::*;
use scars::time::Duration;

/// The tick rate, as the ticks of one second.
fn tick_hz() -> u128 {
    Duration::from_secs(1).as_ticks() as u128
}

/// Whether `duration` is the fewest whole ticks covering `units` of
/// `1 / per_second` seconds.
fn covers(duration: Duration, units: u64, per_second: u64) -> bool {
    let ticks = duration.as_ticks() as u128;
    let span = units as u128 * tick_hz();
    let per_second = per_second as u128;
    ticks * per_second >= span && (ticks == 0 || (ticks - 1) * per_second < span)
}

#[scars::init]
fn init() {
    assert!(covers(Duration::MILLISECOND, 1, 1_000));
    assert!(covers(Duration::MICROSECOND, 1, 1_000_000));
    assert!(covers(Duration::from_millis(1), 1, 1_000));
    assert!(covers(Duration::from_millis(100), 100, 1_000));
    assert!(covers(Duration::from_micros(1), 1, 1_000_000));
    assert!(covers(Duration::from_micros(300), 300, 1_000_000));
    assert!(covers(
        Duration::new(1, 500_000_000),
        1_500_000_000,
        1_000_000_000
    ));

    assert_eq!(Duration::from_millis(1_000), Duration::from_secs(1));
    assert_eq!(Duration::from_micros(1_000_000), Duration::from_secs(1));
    assert_eq!(Duration::from_secs(1).as_millis(), 1_000);
    assert_eq!(Duration::from_secs(1).as_micros(), 1_000_000);
    assert_eq!(Duration::from_secs(1).as_nanos(), 1_000_000_000);
    assert!(Duration::from_millis(1).as_micros() >= 1_000);

    scars_test::test_succeed()
}
