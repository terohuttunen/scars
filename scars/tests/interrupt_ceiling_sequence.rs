//! An interrupt handler enters a ceiling section, leaves it, and enters
//! a section with a lower ceiling that is still at or above the
//! handler's priority. Leaving the first section returns the handler's
//! active priority to its own, so the second section is admitted.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::kernel::exception::set_fault_hook;
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

const STACK_SIZE: usize = 16384;

const IRQ_PRIORITY: Priority = Priority::interrupt(2);
const HIGH_CEILING: Priority = Priority::interrupt(5);
const LOW_CEILING: Priority = Priority::interrupt(3);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

static SECTIONS: AtomicU32 = AtomicU32::new(0);

type IrqF = impl InterruptHandlerFn;
type CheckerF = impl ThreadFn;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(IrqF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    IRQ_HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| {
            CoreCeilingLock::<HIGH_CEILING>::with(|_| {
                SECTIONS.fetch_add(1, Ordering::SeqCst);
            });
            CoreCeilingLock::<LOW_CEILING>::with(|_| {
                SECTIONS.fetch_add(1, Ordering::SeqCst);
            });
        })
        .enable();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            pend_interrupt(Interrupt::IRQ0 as u16);
            scars::delay(Duration::from_millis(10));
            assert_eq!(SECTIONS.load(Ordering::SeqCst), 2);
            scars_test::test_succeed()
        })
        .start();
}
