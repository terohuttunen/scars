//! A ceiling at interrupt priority 0 holds off an event handler at
//! interrupt priority 0. The thread sends the handler an event inside
//! the ceiling section and spins there for a bounded time; the handler
//! records that it ran, and the thread records whether that happened
//! inside the section. The handler runs once the section ends.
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
use scars::time::{Duration, Instant};

#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;
#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;

const HANDLER_PRIORITY: Priority = Priority::interrupt(0);
const CEILING: Priority = HANDLER_PRIORITY;
const CHECKER_PRIORITY: Priority = Priority::thread(1);

/// How long the thread stays in the section after sending the event.
const SPIN: Duration = Duration::from_millis(20);

const TRIGGER: Events = 1 << 0;

static HANDLER_RAN: AtomicBool = AtomicBool::new(false);
static RAN_INSIDE: AtomicBool = AtomicBool::new(false);

type HandlerF = impl EventHandlerFn;
type CheckerF = impl ThreadFn;

static HANDLER: EventHandler<HANDLER_PRIORITY, HandlerF> = EventHandler::new();
static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(HandlerF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    let handler = HANDLER
        .init()
        .attach(|| HANDLER_RAN.store(true, Ordering::SeqCst))
        .sender();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            CoreCeilingLock::<CEILING>::with(|_| {
                handler.send_events(TRIGGER);
                let deadline = Instant::now() + SPIN;
                while Instant::now() < deadline {
                    core::hint::spin_loop();
                }
                RAN_INSIDE.store(HANDLER_RAN.load(Ordering::SeqCst), Ordering::SeqCst);
            });
            scars::delay(Duration::from_millis(10));
            assert!(HANDLER_RAN.load(Ordering::SeqCst));
            assert!(!RAN_INSIDE.load(Ordering::SeqCst));
            scars_test::test_succeed()
        })
        .start();
}
