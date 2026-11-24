//! A delay while holding the preempt lock raises `BlockedUnderLock`:
//! the syscall cannot switch the thread out while its lock holds the
//! scheduler. Exercises the fault hook: the fault ends the test
//! successfully, and returning from `delay` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::PreemptLock;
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
            PreemptLock::<CORE>::with(|_| {
                scars::delay(Duration::from_millis(10));
            });
            scars_test::test_fail()
        })
        .start();
}
