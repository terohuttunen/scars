//! Attaching an interrupt handler to a line the khal dispatches to the
//! kernel itself raises `InterruptReserved` and leaves the line's priority
//! unchanged. Exercises the fault hook: the expected fault ends the test,
//! successfully if the priority held, and a return from `attach` fails
//! it. A khal with no such line passes.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::fault::RuntimeError;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicU8, Ordering};
use scars_khal::InterruptController;

const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

/// The line's priority before the attach.
static PRIORITY_BEFORE: AtomicU8 = AtomicU8::new(0);

/// The first of the khal's kernel lines.
fn kernel_line() -> Option<u16> {
    <scars::khal::HAL as InterruptController>::KERNEL_INTERRUPTS
        .first()
        .copied()
}

fn priority(line: u16) -> u8 {
    <scars::khal::HAL as InterruptController>::get_interrupt_priority(line)
}

type HandlerF = impl InterruptHandlerFn;

static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

#[scars::init]
#[define_opaque(HandlerF)]
fn init() {
    let Some(line) = kernel_line() else {
        scars_test::test_succeed()
    };
    PRIORITY_BEFORE.store(priority(line), Ordering::Relaxed);
    set_fault_hook(|info| {
        if info.error.code() != RuntimeError::INTERRUPT_RESERVED {
            scars_test::expect_fault(info, RuntimeError::INTERRUPT_RESERVED)
        }
        let line = kernel_line().unwrap();
        if priority(line) == PRIORITY_BEFORE.load(Ordering::Relaxed) {
            scars_test::test_succeed()
        } else {
            scars_test::test_fail()
        }
    });

    let _ = HANDLER.init(line).attach(|| {});
    scars::println!(
        "attach admitted kernel line {}: priority {} before, {} after",
        line,
        PRIORITY_BEFORE.load(Ordering::Relaxed),
        priority(line)
    );
    scars_test::test_fail()
}
