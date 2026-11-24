//! Polling a `Sleep` with a waker other than a SCARS task's raises
//! `WrongWaker`. `init` polls a pending `Sleep` with `Waker::noop()`,
//! whose data pointer is null. The expected fault ends the test
//! successfully, and a return from the poll fails it.
#![no_std]
#![no_main]

use core::future::Future;
use core::pin::pin;
use core::task::{Context, Waker};
use scars::fault::RuntimeError;
use scars::set_fault_hook;
use scars::task::Sleep;
use scars::time::Duration;

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::WRONG_WAKER));

    let mut sleep = pin!(Sleep::sleep(Duration::from_secs(1)));
    let mut cx = Context::from_waker(Waker::noop());
    let _ = sleep.as_mut().poll(&mut cx);
    scars_test::test_fail()
}
