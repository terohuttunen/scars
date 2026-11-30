//! A channel `send` from the idle thread raises `IdleThreadBlocked` with
//! room in the channel, where the call would return without blocking:
//! `init` runs in the idle thread, and a call that may block checks its
//! caller on entry. Exercises the fault hook: the fault ends the test
//! successfully, and returning from `send` fails it.
#![no_std]
#![no_main]

use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingChannel;

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::IDLE_THREAD_BLOCKED));

    static CHANNEL: CeilingChannel<u8, 1, { Priority::thread(1) }> = CeilingChannel::new();
    let (tx, _rx) = CHANNEL.split();
    tx.send(1);
    scars_test::test_fail()
}
