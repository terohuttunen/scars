//! Calling `WaitEvents::try_wait` from an interrupt handler raises
//! `InterruptHandlerViolation`. Exercises the fault hook: the expected
//! fault ends the test successfully, and reaching the end without one
//! fails it.
//!
//! An event handler is a software interrupt, so its closure is the
//! shortest route to interrupt context from a test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::events::handler::{EventHandler, EventHandlerFn};
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars::{Events, WaitEvents};
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const THREAD_PRIORITY: Priority = Priority::thread(3);
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

const TRIGGER_EVENT: Events = 1u32;

type ThreadF = impl ThreadFn;
type HandlerF = impl EventHandlerFn;

static STACK: Stack<STACK_SIZE> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");
static HANDLER: EventHandler<HANDLER_PRIORITY, HandlerF> = EventHandler::new();

#[scars::init]
#[define_opaque(ThreadF, HandlerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    let sender = HANDLER
        .init()
        .attach(move || {
            // Interrupt context: must raise InterruptHandlerViolation
            // rather than panicking past the guard.
            let mut context = WaitEvents::with_events(TRIGGER_EVENT);
            let _ = context.try_wait();
            scars_test::test_fail()
        })
        .sender();

    THREAD
        .init(STACK.init())
        .attach(move || {
            sender.send_events(TRIGGER_EVENT);
            scars::delay(Duration::from_secs(60));
            scars_test::test_fail()
        })
        .start();
}
