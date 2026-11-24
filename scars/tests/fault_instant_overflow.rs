//! An `Instant` sum past the clock's range raises `TimeOverflow`.
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and a returned sum fails it.
#![no_std]
#![no_main]

use core::hint::black_box;
use scars::fault::RuntimeError;
use scars::set_fault_hook;
use scars::time::{Duration, Instant};

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::TIME_OVERFLOW));

    let now = black_box(Instant::now());
    black_box(now + black_box(Duration::MAX));
    scars_test::test_fail()
}
