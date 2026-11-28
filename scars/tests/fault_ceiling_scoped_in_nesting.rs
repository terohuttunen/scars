//! A scoped ceiling lock with a lower ceiling than the nesting ceiling
//! section it is taken in raises `CeilingBelowPriority`: the
//! thread's active priority inside the section is the section's
//! ceiling, above the lock's. Exercises the fault hook: the fault ends
//! the test successfully, and returning from `lock` fails it.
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
use scars_khal::InterruptController;
use scars_test::stack;

const THREAD_PRIORITY: Priority = Priority::thread(1);
const OUTER: Priority =
    Priority::interrupt(<scars::khal::HAL as InterruptController>::MAX_INTERRUPT_PRIORITY as u8);
const INNER: Priority = Priority::interrupt(
    <scars::khal::HAL as InterruptController>::MAX_INTERRUPT_PRIORITY as u8 - 1,
);

type RunnerF = impl ThreadFn;

static INNER_LOCK: CeilingLock<INNER> = CeilingLock::new();
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<THREAD_PRIORITY, RunnerF> = Thread::new("runner");

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::CEILING_BELOW_PRIORITY));

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            CeilingLock::<OUTER>::with(|_| {
                // Below the active priority: must raise
                // CeilingBelowPriority.
                let _guard = Pin::static_ref(&INNER_LOCK).lock();
                scars_test::test_fail()
            })
        })
        .start();
}
