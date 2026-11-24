//! A `Duration` difference below zero raises `TimeOverflow`.
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and a returned difference fails it.
#![no_std]
#![no_main]

use core::hint::black_box;
use scars::fault::RuntimeError;
use scars::set_fault_hook;
use scars::time::Duration;

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::TIME_OVERFLOW));

    let short = black_box(Duration::from_ticks(1));
    let long = black_box(Duration::from_ticks(2));
    black_box(short - long);
    scars_test::test_fail()
}
