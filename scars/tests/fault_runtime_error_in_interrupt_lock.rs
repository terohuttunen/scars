//! A runtime error raised with interrupts disabled reaches the fault
//! path as that runtime error. `init` locks an `InterruptLock` twice,
//! which raises `LockAlreadyHeld` while the first lock holds interrupts
//! disabled. The expected fault ends the test successfully, and a return
//! from the second lock fails it.
#![no_std]
#![no_main]

use scars::fault::RuntimeError;
use scars::set_fault_hook;
use scars::sync::InterruptLock;

static LOCK: InterruptLock = InterruptLock::new();

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::LOCK_ALREADY_HELD));

    let _outer = LOCK.lock();
    let _inner = LOCK.lock();
    scars_test::test_fail()
}
