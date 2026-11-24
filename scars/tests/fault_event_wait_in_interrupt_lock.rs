//! `WaitEvents::wait_until` inside an interrupt-lock section raises
//! `BlockedUnderLock`: the switch away from the holder runs the next
//! thread with interrupts enabled while the section is open. Exercises
//! the fault hook: the expected fault ends the test successfully, and
//! returning from the wait fails it.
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
use scars::time::{Duration, Instant};
use scars_test::stack;

const CORE: scars::CoreId = scars::CoreId::DEFAULT;
const WAITER_PRIORITY: Priority = Priority::thread(3);
const TIMEOUT: Duration = Duration::from_millis(2);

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
            let deadline = Instant::now() + TIMEOUT;
            InterruptLock::<CORE>::with(|_| {
                let _ = WaitEvents::with_events(1).wait_until(deadline);
            });
            scars_test::test_fail()
        })
        .start();
}
