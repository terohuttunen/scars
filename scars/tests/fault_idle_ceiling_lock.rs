//! A ceiling section entered from the idle thread raises
//! `IdleThreadCeilingLock`: `init` runs in the idle thread of the
//! default core. Exercises the fault hook: the fault ends the test
//! successfully, and entering the section fails it.
#![no_std]
#![no_main]

use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;

const CEILING: Priority = Priority::thread(1);

#[scars::init]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    CoreCeilingLock::<CEILING>::with(|_| scars_test::test_fail())
}
