//! A thread built and started inside an interrupt-ceiling section runs
//! with the threshold down once the section ends: the section's ceiling
//! is its builder's, not the new thread's, so the new thread's delay
//! blocks. A fault fails the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const CEILING: Priority = Priority::interrupt(1);
const STARTER_PRIORITY: Priority = Priority::thread(1);
const STARTED_PRIORITY: Priority = Priority::thread(2);

type StarterF = impl ThreadFn;
static STARTER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static STARTER: Thread<STARTER_PRIORITY, StarterF> = Thread::new("starter");

type StartedF = impl ThreadFn;
static STARTED_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static STARTED: Thread<STARTED_PRIORITY, StartedF> = Thread::new("started");

#[scars::init]
#[define_opaque(StarterF, StartedF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    STARTER
        .init(STARTER_STACK.init())
        .attach(|| {
            CoreCeilingLock::<CEILING>::with(|_| {
                STARTED
                    .init(STARTED_STACK.init())
                    .attach(|| {
                        scars::delay(Duration::from_millis(1));
                        scars_test::test_succeed()
                    })
                    .start();
            });
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();
}
