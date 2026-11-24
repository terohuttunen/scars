//! `thread_yield` inside an interrupt-ceiling section raises
//! `BlockedUnderLock`. Exercises the fault hook: the expected fault
//! ends the test successfully, and returning from the yield fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingLock;
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const CEILING: Priority = Priority::interrupt(1);
const YIELDER_PRIORITY: Priority = Priority::thread(3);

type YielderF = impl ThreadFn;
static YIELDER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static YIELDER: Thread<YIELDER_PRIORITY, YielderF> = Thread::new("yielder");

#[scars::init]
#[define_opaque(YielderF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    YIELDER
        .init(YIELDER_STACK.init())
        .attach(|| {
            CeilingLock::<CEILING>::with(|_| scars::thread_yield());
            scars_test::test_fail()
        })
        .start();
}
