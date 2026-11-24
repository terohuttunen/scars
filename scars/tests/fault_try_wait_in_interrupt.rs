//! Calling `WaitEvents::try_wait` from an interrupt handler raises
//! `NotInThread`. Exercises the fault hook: the expected
//! fault ends the test successfully, and reaching the end without one
//! fails it.
//!
//! An event handler is a software interrupt, so its closure is the
//! shortest route to interrupt context from a test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars::{Events, WaitEvents};
use scars_test::stack;

const THREAD_PRIORITY: Priority = Priority::thread(3);
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

const TRIGGER_EVENT: Events = 1u32;

type ThreadF = impl ThreadFn;
type HandlerF = impl EventHandlerFn;

static STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");
static HANDLER: EventHandler<HANDLER_PRIORITY, HandlerF> = EventHandler::new();

#[scars::init]
#[define_opaque(ThreadF, HandlerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::NOT_IN_THREAD));

    let sender = HANDLER
        .init()
        .attach(move || {
            // Interrupt context: must raise NotInThread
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
