//! A delay while holding a scoped ceiling lock guard raises
//! `BlockedUnderLock`: the blocked holder would hold off every thread at
//! or below the ceiling until it woke. Exercises the fault hook: the
//! expected fault ends the test successfully, and returning from the
//! delay fails it.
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

const THREAD_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = Priority::thread(5);

type ThreadF = impl ThreadFn;

static STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");

static LOCK: CeilingLock<CEILING> = CeilingLock::new();

#[scars::init]
#[define_opaque(ThreadF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    THREAD
        .init(STACK.init())
        .attach(|| {
            let _guard = Pin::static_ref(&LOCK).lock();
            scars::delay(Duration::from_millis(2));
            scars_test::test_fail()
        })
        .start();
}
