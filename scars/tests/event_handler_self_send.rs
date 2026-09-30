//! An event handler that sends itself an event runs again for it, with
//! no send from another context. The handler re-sends until it has run
//! `ROUNDS` times; one send from the driver thread starts it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Events;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn, EventSender};
use scars::prelude::*;
use scars::sync::OnceLock;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const DRIVER_PRIORITY: Priority = Priority::thread(2);
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

const ROUNDS: u32 = 8;
const AGAIN: Events = 1 << 0;

static RUNS: AtomicU32 = AtomicU32::new(0);
static SELF_SENDER: OnceLock<EventSender> = OnceLock::new();

type DriverF = impl ThreadFn;
type HandlerF = impl EventHandlerFn;

static DRIVER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static DRIVER: Thread<DRIVER_PRIORITY, DriverF> = Thread::new("driver");
static HANDLER: EventHandler<HANDLER_PRIORITY, HandlerF> = EventHandler::new();

#[scars::init]
#[define_opaque(DriverF, HandlerF)]
fn init() {
    let sender = HANDLER
        .init()
        .attach(|| {
            let runs = RUNS.fetch_add(1, Ordering::SeqCst) + 1;
            if runs < ROUNDS {
                SELF_SENDER.get().unwrap().send_events(AGAIN);
            }
        })
        .sender();
    let _ = SELF_SENDER.set(sender);

    DRIVER
        .init(DRIVER_STACK.init())
        .attach(move || {
            sender.send_events(AGAIN);
            for _ in 0..100 {
                if RUNS.load(Ordering::SeqCst) == ROUNDS {
                    scars_test::test_succeed();
                }
                scars::delay(Duration::from_millis(10));
            }
            scars::printkln!("ran {} of {}", RUNS.load(Ordering::SeqCst), ROUNDS);
            scars_test::test_fail()
        })
        .start();
}
