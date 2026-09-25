//! `Notify::wait_until` inside an interrupt-ceiling section raises
//! `BlockingForbidden`: the threshold masks the service call that
//! commits the block. Exercises the fault hook: the expected fault ends
//! the test successfully, and returning from the wait fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::{CoreCeilingLock, CorePreemptLock, Notify};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const CORE: scars::CoreId = scars::CoreId::DEFAULT;
const WAITER_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = Priority::interrupt(1);
const TIMEOUT: Duration = Duration::from_millis(2);

static NOTIFY: Notify<CorePreemptLock<CORE>> = Notify::new();

type WaiterF = impl ThreadFn;
static WAITER_STACK: Stack<STACK_SIZE> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");

#[scars::init]
#[define_opaque(WaiterF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    WAITER
        .init(WAITER_STACK.init())
        .attach(|| {
            let deadline = Instant::now() + TIMEOUT;
            CoreCeilingLock::<CEILING>::with(|_| {
                let _ = NOTIFY.wait_until(deadline);
            });
            scars_test::test_fail()
        })
        .start();
}
