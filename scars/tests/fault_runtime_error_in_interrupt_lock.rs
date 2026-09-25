//! A runtime error raised with interrupts disabled reaches the fault
//! path as that runtime error. `init` locks an `InterruptLock` twice,
//! which raises `RecursiveLock` while the first lock holds interrupts
//! disabled. The fault hook tells a runtime error, which carries the
//! location that raised it, from a hardware fault, which carries none.
#![no_std]
#![no_main]

use scars::kernel::exception::set_fault_hook;
use scars::sync::InterruptLock;

static LOCK: InterruptLock = InterruptLock::new(scars::CoreId::DEFAULT);

#[scars::init]
fn init() {
    set_fault_hook(|info| {
        if info.location.is_some() {
            scars_test::test_succeed()
        } else {
            scars_test::test_fail()
        }
    });

    let _outer = LOCK.lock();
    let _inner = LOCK.lock();
    scars_test::test_fail()
}
