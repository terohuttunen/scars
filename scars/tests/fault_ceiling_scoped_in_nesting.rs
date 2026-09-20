//! A scoped ceiling lock with a lower ceiling than the nesting ceiling
//! section it is taken in raises `CeilingPriorityViolation`: the
//! thread's active priority inside the section is the section's
//! ceiling, above the lock's. Exercises the fault hook: the fault ends
//! the test successfully, and returning from `lock` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::pin::Pin;
use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::thread::{Thread, ThreadFn};

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const THREAD_PRIORITY: Priority = Priority::thread(1);
const OUTER: Priority = Priority::interrupt(5);
const INNER: Priority = Priority::interrupt(2);

type RunnerF = impl ThreadFn;

static INNER_LOCK: CoreCeilingLock<INNER> = CoreCeilingLock::new();
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<THREAD_PRIORITY, RunnerF> = Thread::new("runner");

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            CoreCeilingLock::<OUTER>::with(|_| {
                // Below the active priority: must raise
                // CeilingPriorityViolation.
                let _guard = Pin::static_ref(&INNER_LOCK).lock();
                scars_test::test_fail()
            })
        })
        .start();
}
