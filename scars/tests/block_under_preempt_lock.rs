//! A drain-driven block cannot commit while the preempt lock is held —
//! the service call stays pended — so arming and then pending one must
//! raise `BlockingForbidden` rather than returning as if it had waited.
//!
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and reaching the end without one fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::{CorePreemptLock, Notify};
use scars::thread::{Thread, ThreadFn};

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const CORE: scars::CoreId = scars::CoreId::DEFAULT;
const BLOCKER_PRIORITY: Priority = Priority::thread(3);

static NOTIFY: Notify<CorePreemptLock<CORE>> = Notify::new();

type BlockerF = impl ThreadFn;
static BLOCKER_STACK: Stack<STACK_SIZE> = Stack::new();
static BLOCKER: Thread<BLOCKER_PRIORITY, BlockerF> = Thread::new("blocker");

#[scars::init]
#[define_opaque(BlockerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    BLOCKER
        .init(BLOCKER_STACK.init())
        .attach(move || {
            CorePreemptLock::<CORE>::with(|_| {
                // Nothing can wake this, and the block cannot commit:
                // must fault instead of returning.
                NOTIFY.wait();
            });
            scars_test::test_fail()
        })
        .start();
}
