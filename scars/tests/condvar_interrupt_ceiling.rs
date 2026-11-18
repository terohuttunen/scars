//! `CeilingCondvar` paired with a `CeilingMutex` at an interrupt
//! ceiling: the wait releases the mutex inside the condvar's ceiling
//! section and blocks, a lower-priority thread takes the mutex and
//! notifies, and the wait returns holding the mutex.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::{CeilingCondvar, CeilingMutex};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const CEILING: Priority = Priority::interrupt(1);

static MUTEX: CeilingMutex<u32, CEILING> = CeilingMutex::new(0);
static CVAR: CeilingCondvar<CEILING> = CeilingCondvar::new();

type WaiterF = impl ThreadFn;
type NotifierF = impl ThreadFn;

static WAITER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WAITER: Thread<{ Priority::thread(2) }, WaiterF> = Thread::new("waiter");
static NOTIFIER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static NOTIFIER: Thread<{ Priority::thread(1) }, NotifierF> = Thread::new("notifier");

#[scars::init]
#[define_opaque(WaiterF, NotifierF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    WAITER
        .init(WAITER_STACK.init())
        .attach(|| {
            let guard = MUTEX.lock();
            let deadline = Instant::now() + Duration::from_millis(100);
            let value = match CVAR.wait_while_until(guard, |value| *value == 0, deadline) {
                Ok(guard) => *guard,
                Err(_) => scars_test::test_fail(),
            };
            assert_eq!(value, 1);
            scars_test::test_succeed()
        })
        .start();

    NOTIFIER
        .init(NOTIFIER_STACK.init())
        .attach(|| {
            *MUTEX.lock() = 1;
            CVAR.notify_one();
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();
}
