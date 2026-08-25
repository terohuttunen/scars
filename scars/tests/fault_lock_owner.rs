//! Releasing a ceiling lock from a thread that does not own it raises
//! `LockOwnerViolation`. Exercises the fault hook: the expected fault ends
//! the test successfully, and reaching the end without one fails it.
//!
//! RELEASER sits *above* the ceiling, which is the only way a second
//! thread can run while the lock is held — a thread at or below the
//! ceiling is masked out by the protocol.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::pin::Pin;
use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const HOLDER_PRIORITY: Priority = Priority::thread(3);
const RELEASER_PRIORITY: Priority = Priority::thread(7);
const CEILING: Priority = HOLDER_PRIORITY;

type HolderF = impl ThreadFn;
type ReleaserF = impl ThreadFn;

static HOLDER_STACK: Stack<STACK_SIZE> = Stack::new();
static HOLDER: Thread<HOLDER_PRIORITY, HolderF> = Thread::new("holder");
static RELEASER_STACK: Stack<STACK_SIZE> = Stack::new();
static RELEASER: Thread<RELEASER_PRIORITY, ReleaserF> = Thread::new("releaser");

static LOCK: CoreCeilingLock<CEILING> = CoreCeilingLock::new();

#[scars::init]
#[define_opaque(HolderF, ReleaserF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    // Take the lock and park while still holding it, so it has an
    // owner that is not RELEASER.
    HOLDER
        .init(HOLDER_STACK.init())
        .attach(move || {
            let _guard = Pin::static_ref(&LOCK).lock();
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    RELEASER
        .init(RELEASER_STACK.init())
        .attach(move || {
            // Not the owner: must raise LockOwnerViolation.
            unsafe { Pin::static_ref(&LOCK).unlock() };
            scars_test::test_fail()
        })
        .start();
}
