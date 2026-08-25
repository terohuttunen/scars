//! `InterruptCondvar` paired with `InterruptMutex`: the wait releases the
//! mutex while parked and holds it again on return.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::{InterruptCondvar, InterruptMutex};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const WAITER_PRIORITY: Priority = Priority::thread(3);
const NOTIFIER_PRIORITY: Priority = Priority::thread(5);
const CHECKER_PRIORITY: Priority = Priority::thread(1);
const CHANNEL_CEILING: Priority = NOTIFIER_PRIORITY;

type WaiterF = impl ThreadFn;
type NotifierF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static WAITER_STACK: Stack<STACK_SIZE> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");
static NOTIFIER_STACK: Stack<STACK_SIZE> = Stack::new();
static NOTIFIER: Thread<NOTIFIER_PRIORITY, NotifierF> = Thread::new("notifier");
static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

static LOCK: InterruptMutex<u32> = InterruptMutex::new(0);
static CVAR: InterruptCondvar = InterruptCondvar::new();

#[scars::init]
#[define_opaque(WaiterF, NotifierF, CheckerF)]
fn init() {
    let (done_tx, done_rx) = make_channel!(u8, 1, CHANNEL_CEILING);

    WAITER
        .init(WAITER_STACK.init())
        .attach(move || {
            let mut guard = LOCK.lock();
            // The mutex must be released while parked, or the notifier
            // could never take it to publish the value.
            guard = CVAR.wait_while(guard, |v| *v == 0);
            assert_eq!(*guard, 7);

            // The returned guard holds the mutex again: writing through
            // it is exclusive, and the drop below is the release.
            *guard += 1;
            assert_eq!(*guard, 8);
            drop(guard);

            done_tx.send(0);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    NOTIFIER
        .init(NOTIFIER_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(20));
            *LOCK.lock() = 7;
            CVAR.notify_one();
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            assert_eq!(done_rx.recv(), 0);
            assert_eq!(*LOCK.lock(), 8);
            scars_test::test_succeed()
        })
        .start();
}
