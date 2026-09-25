//! A delay inside an interrupt-ceiling section raises
//! `BlockingForbidden`: the switch away from the holder restores the
//! incoming thread's threshold, which admits the interrupts the section
//! masks. The thread sends an event handler at the ceiling an event
//! inside the section and delays there. Exercises the fault hook: the
//! expected fault ends the test successfully, and returning from the
//! delay fails it, reporting whether the handler ran inside the
//! section.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Events;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const THREAD_PRIORITY: Priority = Priority::thread(3);
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);
const CEILING: Priority = HANDLER_PRIORITY;

const TRIGGER_EVENT: Events = 1u32;

static INSIDE: AtomicBool = AtomicBool::new(false);
static RAN_INSIDE: AtomicBool = AtomicBool::new(false);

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
        .attach(|| {
            if INSIDE.load(Ordering::SeqCst) {
                RAN_INSIDE.store(true, Ordering::SeqCst);
            }
        })
        .sender();

    THREAD
        .init(STACK.init())
        .attach(move || {
            CoreCeilingLock::<CEILING>::with(|_| {
                INSIDE.store(true, Ordering::SeqCst);
                sender.send_events(TRIGGER_EVENT);
                scars::delay(Duration::from_millis(2));
                INSIDE.store(false, Ordering::SeqCst);
            });
            scars::printkln!(
                "handler ran inside the section: {}",
                RAN_INSIDE.load(Ordering::SeqCst)
            );
            scars_test::test_fail()
        })
        .start();
}
