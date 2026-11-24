//! `WaitEvents::try_wait` inside an interrupt-lock section raises
//! `BlockedUnderLock`: no wait runs with interrupts disabled, whether
//! or not it may suspend. Exercises the fault hook: the expected fault
//! ends the test successfully, and returning from the wait fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::WaitEvents;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::InterruptLock;
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const CORE: scars::CoreId = scars::CoreId::DEFAULT;
const WAITER_PRIORITY: Priority = Priority::thread(3);

type WaiterF = impl ThreadFn;
static WAITER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");

#[scars::init]
#[define_opaque(WaiterF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    WAITER
        .init(WAITER_STACK.init())
        .attach(|| {
            InterruptLock::<CORE>::with(|_| {
                let _ = WaitEvents::with_events(1).try_wait();
            });
            scars_test::test_fail()
        })
        .start();
}
