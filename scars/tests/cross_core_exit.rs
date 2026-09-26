//! A test finished on the second core ends the run: the exit reaches
//! the debugger from whichever core makes it. The thread on core 1
//! succeeds the test while core 0's thread delays.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const PRIORITY: Priority = Priority::thread(2);

type Core0F = impl ThreadFn;
type Core1F = impl ThreadFn;

static STACK0: Stack<{ stack::SMALL }> = Stack::new();
static CORE0: Thread<PRIORITY, Core0F, { CoreId::DEFAULT }> = Thread::new("core0");
static STACK1: Stack<{ stack::SMALL }> = Stack::new();
static CORE1: Thread<PRIORITY, Core1F, { CoreId::new(1) }> = Thread::new("core1");

#[scars::init]
#[define_opaque(Core0F, Core1F)]
fn init() {
    CORE0
        .init(STACK0.init())
        .attach(|| {
            loop {
                scars::delay(Duration::from_millis(10));
            }
        })
        .start();

    CORE1
        .init(STACK1.init())
        .attach(|| {
            scars::delay(Duration::from_millis(10));
            scars_test::test_succeed()
        })
        .start();
}
