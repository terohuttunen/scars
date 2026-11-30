//! A condition variable wait from a thread that holds a ceiling lock
//! besides the mutex it waits with raises `BlockedUnderLock`: the wait
//! gives up the mutex's ceiling and would block holding the other.
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and returning from the wait fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::{CeilingCondvar, CeilingLock, CeilingMutex};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const THREAD_PRIORITY: Priority = Priority::thread(3);
const OUTER_CEILING: Priority = Priority::thread(4);
const CEILING: Priority = Priority::thread(5);

type ThreadF = impl ThreadFn;

static STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");

static MUTEX: CeilingMutex<bool, CEILING> = CeilingMutex::new(false);
static CVAR: CeilingCondvar<CEILING> = CeilingCondvar::new();

#[scars::init]
#[define_opaque(ThreadF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    THREAD
        .init(STACK.init())
        .attach(|| {
            CeilingLock::<OUTER_CEILING>::with(|_| {
                let guard = MUTEX.lock();
                let _guard = CVAR.wait(guard);
            });
            scars_test::test_fail()
        })
        .start();
}
