//! Polling a `Sleep` with a waker other than a SCARS task's raises
//! `ForeignWaker`. `init` polls a pending `Sleep` with `Waker::noop()`,
//! whose data pointer is null. The fault hook tells a runtime error,
//! which carries the location that raised it, from a hardware fault,
//! which carries none; a return from the poll fails the test.
#![no_std]
#![no_main]

use core::future::Future;
use core::pin::pin;
use core::task::{Context, Waker};
use scars::kernel::exception::set_fault_hook;
use scars::task::Sleep;
use scars::time::Duration;

#[scars::init]
fn init() {
    set_fault_hook(|info| {
        if info.location.is_some() {
            scars_test::test_succeed()
        } else {
            scars_test::test_fail()
        }
    });

    let mut sleep = pin!(Sleep::sleep(Duration::from_secs(1)));
    let mut cx = Context::from_waker(Waker::noop());
    let _ = sleep.as_mut().poll(&mut cx);
    scars_test::test_fail()
}
