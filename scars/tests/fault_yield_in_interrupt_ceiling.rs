//! `thread_yield` inside an interrupt-ceiling section raises
//! `BlockingForbidden`. Exercises the fault hook: the expected fault
//! ends the test successfully, and returning from the yield fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::thread::{Thread, ThreadFn};

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const CEILING: Priority = Priority::interrupt(1);
const YIELDER_PRIORITY: Priority = Priority::thread(3);

type YielderF = impl ThreadFn;
static YIELDER_STACK: Stack<STACK_SIZE> = Stack::new();
static YIELDER: Thread<YIELDER_PRIORITY, YielderF> = Thread::new("yielder");

#[scars::init]
#[define_opaque(YielderF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    YIELDER
        .init(YIELDER_STACK.init())
        .attach(|| {
            CoreCeilingLock::<CEILING>::with(|_| scars::thread_yield());
            scars_test::test_fail()
        })
        .start();
}
