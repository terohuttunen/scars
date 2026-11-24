//! A delay inside an interrupt-lock section raises `BlockedUnderLock`:
//! the switch away from the holder runs the next thread with interrupts
//! enabled while the section is open. Exercises the fault hook: the
//! expected fault ends the test successfully, and returning from the
//! delay fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::InterruptLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const CORE: scars::CoreId = scars::CoreId::DEFAULT;
const SLEEPER_PRIORITY: Priority = Priority::thread(3);

type SleeperF = impl ThreadFn;
static SLEEPER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static SLEEPER: Thread<SLEEPER_PRIORITY, SleeperF> = Thread::new("sleeper");

#[scars::init]
#[define_opaque(SleeperF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    SLEEPER
        .init(SLEEPER_STACK.init())
        .attach(|| {
            InterruptLock::<CORE>::with(|_| {
                scars::delay(Duration::from_millis(2));
            });
            scars_test::test_fail()
        })
        .start();
}
