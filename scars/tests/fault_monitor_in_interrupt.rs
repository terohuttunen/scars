//! Restarting an execution-time monitor window from an interrupt handler
//! raises `NotInThread`. Exercises the fault hook: the
//! expected fault ends the test successfully, and reaching the end
//! without one fails it.
//!
//! An event handler is a software interrupt, so its closure is the
//! shortest route to interrupt context from a test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Events;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::OnceLock;
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::Duration;
use scars_test::stack;

const THREAD_PRIORITY: Priority = Priority::thread(3);
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

const TRIGGER_EVENT: Events = 1u32;
const BUDGET_EVENT: Events = 2u32;

type ThreadF = impl ThreadFn;
type HandlerF = impl EventHandlerFn;

static STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");
static HANDLER: EventHandler<HANDLER_PRIORITY, HandlerF> = EventHandler::new();
/// The monitored thread, published for the handler.
static TARGET: OnceLock<ThreadRef> = OnceLock::new();

#[scars::init]
#[define_opaque(ThreadF, HandlerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::NOT_IN_THREAD));

    let handler_sender = HANDLER
        .init()
        .attach(move || {
            // Interrupt context: must raise NotInThread.
            TARGET.get().unwrap().restart_execution_time_monitor();
            scars_test::test_fail()
        })
        .sender();

    let thread = THREAD
        .init(STACK.init())
        .monitor(Duration::from_secs(1), handler_sender, BUDGET_EVENT)
        .attach(move || {
            handler_sender.send_events(TRIGGER_EVENT);
            scars::delay(Duration::from_secs(60));
            scars_test::test_fail()
        });
    let _ = TARGET.set(thread.get_ref());
    thread.start();
}
