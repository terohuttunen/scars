//! An event handler bound to core 1 must run on core 1, whichever core
//! sends to it.
//!
//! `init` and the sending thread run on core 0. The handler records the
//! core it actually ran on, and the sender checks it. Queuing the handler
//! on the sender's core instead runs it with the wrong core's interrupt
//! threshold and local storage, which this catches as core 0.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Events;
use scars::Stack;
use scars::events::handler::{EventHandler, EventHandlerFn};
use scars::prelude::*;
use scars::sync::atomic::{AtomicU8, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test;

const STACK_SIZE: usize = 1024;

const SENDER_PRIORITY: Priority = Priority::thread(3);
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);
const TRIGGER_EVENT: Events = 1u32;

/// Distinct from any real core index, so "never ran" is not mistaken
/// for "ran on core 0".
const NOT_RUN: u8 = 0xFF;
static HANDLER_CORE: AtomicU8 = AtomicU8::new(NOT_RUN);

type SenderF = impl ThreadFn;
type HandlerF = impl EventHandlerFn;

static STACK: Stack<STACK_SIZE> = Stack::new();
static SENDER: Thread<SENDER_PRIORITY, SenderF, { CoreId::DEFAULT }> = Thread::new("sender");
static HANDLER: EventHandler<HANDLER_PRIORITY, HandlerF, { CoreId::new(1) }> = EventHandler::new();

#[scars::init]
#[define_opaque(SenderF, HandlerF)]
fn init() {
    let sender = HANDLER
        .init()
        .attach(|| {
            HANDLER_CORE.store(CoreId::current().as_u8(), Ordering::SeqCst);
        })
        .sender();

    SENDER
        .init(STACK.init())
        .attach(move || {
            sender.send_events(TRIGGER_EVENT);

            // The handler runs on the other core, reached through its
            // service call, so poll rather than assume it has already run.
            for _ in 0..100 {
                match HANDLER_CORE.load(Ordering::SeqCst) {
                    NOT_RUN => scars::delay(Duration::from_millis(10)),
                    1 => scars_test::test_succeed(),
                    _ => scars_test::test_fail(),
                }
            }

            // Never ran at all.
            scars_test::test_fail()
        })
        .start();
}
