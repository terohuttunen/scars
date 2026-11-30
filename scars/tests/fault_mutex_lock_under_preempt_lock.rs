//! An inheritance mutex taken inside a preempt lock section raises
//! `BlockedUnderLock` with the mutex free, which the call would take
//! without blocking: an acquisition may block, so it checks its caller
//! on entry. Exercises the fault hook: the expected fault ends the test
//! successfully, and returning from `lock` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::{Mutex, PreemptLock};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const THREAD_PRIORITY: Priority = Priority::thread(3);

type ThreadF = impl ThreadFn;

static STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");

static MUTEX: Mutex<u32> = Mutex::new(0);

#[scars::init]
#[define_opaque(ThreadF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    THREAD
        .init(STACK.init())
        .attach(|| {
            <PreemptLock>::with(|_| {
                let _guard = MUTEX.lock();
            });
            scars_test::test_fail()
        })
        .start();
}
