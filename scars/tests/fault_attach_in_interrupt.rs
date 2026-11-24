//! Attaching an interrupt handler from an event handler raises
//! `NotInThread`. Exercises the fault hook: the expected
//! fault ends the test successfully, and a return from `attach` fails
//! it.
//!
//! An event handler is a software interrupt, so its closure is the
//! shortest route to interrupt context from a test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Events;
use scars::events::{EventHandler, EventHandlerFn};
use scars::fault::RuntimeError;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;

const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

/// An interrupt number every khal accepts and none takes for the
/// kernel.
const LINE: u16 = 2;

const TRIGGER_EVENT: Events = 1u32;

type HandlerF = impl EventHandlerFn;
type LateF = impl InterruptHandlerFn;

static HANDLER: EventHandler<HANDLER_PRIORITY, HandlerF> = EventHandler::new();
static LATE: InterruptHandler<HANDLER_PRIORITY, LateF> = InterruptHandler::new();

#[define_opaque(LateF)]
fn attach_late() {
    let _ = LATE.init(LINE).attach(|| {});
}

#[scars::init]
#[define_opaque(HandlerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::NOT_IN_THREAD));

    let sender = HANDLER
        .init()
        .attach(|| {
            attach_late();
            scars_test::test_fail()
        })
        .sender();
    sender.send_events(TRIGGER_EVENT);
}
