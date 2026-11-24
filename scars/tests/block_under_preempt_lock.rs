//! A drain-driven block cannot commit while the preempt lock is held —
//! the service call stays pended — so arming and then pending one must
//! raise `BlockedUnderLock` rather than returning as if it had waited.
//!
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and reaching the end without one fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::{Notify, PreemptLock};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const CORE: scars::CoreId = scars::CoreId::DEFAULT;
const BLOCKER_PRIORITY: Priority = Priority::thread(3);

static NOTIFY: Notify<PreemptLock<CORE>> = Notify::new();

type BlockerF = impl ThreadFn;
static BLOCKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static BLOCKER: Thread<BLOCKER_PRIORITY, BlockerF> = Thread::new("blocker");

#[scars::init]
#[define_opaque(BlockerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    BLOCKER
        .init(BLOCKER_STACK.init())
        .attach(move || {
            PreemptLock::<CORE>::with(|_| {
                // Nothing can wake this, and the block cannot commit:
                // must fault instead of returning.
                NOTIFY.wait();
            });
            scars_test::test_fail()
        })
        .start();
}
