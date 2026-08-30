//! A `Notify::arm` whose `WaitMarker` never reaches a barrier must undo
//! the arm. Otherwise the thread stays queued on a wait list it never
//! blocks on, and its next wait trips the list's single-owner assert.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::{CoreCeilingLock, Notify};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const WAITER_PRIORITY: Priority = Priority::thread(3);
const NOTIFIER_PRIORITY: Priority = Priority::thread(5);
const CEILING: Priority = NOTIFIER_PRIORITY;

static NOTIFY: Notify<CoreCeilingLock<CEILING>> = Notify::new();

type WaiterF = impl ThreadFn;
type NotifierF = impl ThreadFn;
static WAITER_STACK: Stack<STACK_SIZE> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");
static NOTIFIER_STACK: Stack<STACK_SIZE> = Stack::new();
static NOTIFIER: Thread<NOTIFIER_PRIORITY, NotifierF> = Thread::new("notifier");

#[scars::init]
#[define_opaque(WaiterF, NotifierF)]
fn init() {
    NOTIFIER
        .init(NOTIFIER_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(50));
            NOTIFY.notify_one();
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    WAITER
        .init(WAITER_STACK.init())
        .attach(move || {
            // Arm, then drop the marker instead of returning it as
            // `BarrierResult::Wait`. The arm must be undone.
            CoreCeilingLock::<CEILING>::with(|key| {
                let _ = NOTIFY.arm(key);
            });

            // A stale arm makes this second one trip
            // "Cannot acquire a node that is already in a list".
            NOTIFY.wait();
            scars_test::test_succeed();
        })
        .start();
}
