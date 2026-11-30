//! Releasing a ceiling lock from a thread that does not own it raises
//! `LockNotOwned`. Exercises the fault hook: the expected fault ends
//! the test successfully, and reaching the end without one fails it.
//!
//! RELEASER sits *above* the ceiling, which is the only way a second
//! thread can run while the lock is held — a thread at or below the
//! ceiling is masked out by the protocol. HOLDER spins holding the lock,
//! since a thread holding a ceiling lock does not block, and RELEASER
//! preempts it once its delay ends. WATCHDOG, also above the ceiling,
//! fails the test when no fault ends it first.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::pin::Pin;
use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const HOLDER_PRIORITY: Priority = Priority::thread(3);
const RELEASER_PRIORITY: Priority = Priority::thread(7);
const WATCHDOG_PRIORITY: Priority = Priority::thread(8);
const CEILING: Priority = HOLDER_PRIORITY;

type HolderF = impl ThreadFn;
type ReleaserF = impl ThreadFn;
type WatchdogF = impl ThreadFn;

static HOLDER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static HOLDER: Thread<HOLDER_PRIORITY, HolderF> = Thread::new("holder");
static RELEASER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RELEASER: Thread<RELEASER_PRIORITY, ReleaserF> = Thread::new("releaser");
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

static LOCK: CeilingLock<CEILING> = CeilingLock::new();

#[scars::init]
#[define_opaque(HolderF, ReleaserF, WatchdogF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::LOCK_NOT_OWNED));

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(500));
            scars_test::test_fail()
        })
        .start();

    // Started ahead of HOLDER: RELEASER runs at once and delays, and
    // wakes while HOLDER spins holding the lock.
    RELEASER
        .init(RELEASER_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(10));
            // Not the owner: must raise LockNotOwned.
            unsafe { Pin::static_ref(&LOCK).unlock() };
            scars_test::test_fail()
        })
        .start();

    // Take the lock and spin while still holding it, so it has an owner
    // that is not RELEASER.
    HOLDER
        .init(HOLDER_STACK.init())
        .attach(move || {
            let _guard = Pin::static_ref(&LOCK).lock();
            loop {
                core::hint::spin_loop();
            }
        })
        .start();
}
