//! A ceiling section entered from the idle thread raises
//! `IdleThreadCeilingLock`: `init` runs in the idle thread of the
//! default core. Exercises the fault hook: the fault ends the test
//! successfully, and entering the section fails it.
#![no_std]
#![no_main]

use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingLock;

const CEILING: Priority = Priority::thread(1);

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::IDLE_THREAD_CEILING_LOCK));

    CeilingLock::<CEILING>::with(|_| scars_test::test_fail())
}
