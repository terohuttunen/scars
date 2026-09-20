//! A delay from the idle thread raises `IdleThreadSuspend`: `init`
//! runs in the idle thread, which must stay ready. Exercises the fault
//! hook: the fault ends the test successfully, and returning from
//! `delay` fails it.
#![no_std]
#![no_main]

use scars::kernel::exception::set_fault_hook;
use scars::time::Duration;

#[scars::init]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    scars::delay(Duration::from_millis(10));
    scars_test::test_fail()
}
