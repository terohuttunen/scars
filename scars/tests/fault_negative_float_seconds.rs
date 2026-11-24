//! A negative float number of seconds raises `TimeOverflow`. Exercises
//! the fault hook: the expected fault ends the test successfully, and a
//! returned duration fails it.
#![no_std]
#![no_main]

use core::hint::black_box;
use scars::fault::RuntimeError;
use scars::set_fault_hook;
use scars::time::Duration;

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::TIME_OVERFLOW));

    black_box(Duration::from_secs_f64(black_box(-1.0)));
    scars_test::test_fail()
}
