//! Attaching a second interrupt handler to a line that has one attached
//! raises `InterruptAlreadyAttached`. Exercises the fault hook: the
//! expected fault ends the test successfully, and a return from the
//! second `attach` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::fault::RuntimeError;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;

const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

/// An interrupt number every khal accepts and none takes for the
/// kernel.
const LINE: u16 = 2;

type FirstF = impl InterruptHandlerFn;
type SecondF = impl InterruptHandlerFn;

static FIRST: InterruptHandler<HANDLER_PRIORITY, FirstF> = InterruptHandler::new();
static SECOND: InterruptHandler<HANDLER_PRIORITY, SecondF> = InterruptHandler::new();

#[scars::init]
#[define_opaque(FirstF, SecondF)]
fn init() {
    let _ = FIRST.init(LINE).attach(|| {});

    // A fault from the first attach fails the test: the hook is not yet
    // armed.
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::INTERRUPT_ALREADY_ATTACHED));

    let _ = SECOND.init(LINE).attach(|| {});
    scars_test::test_fail()
}
