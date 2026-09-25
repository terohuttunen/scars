//! A ceiling at the highest interrupt priority holds off an interrupt
//! handler at that priority. The thread pends the interrupt inside the
//! ceiling section and spins there for a bounded time; the handler
//! records that it ran, and whether that happened inside the section.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::kernel::exception::set_fault_hook;
use scars::khal::pac::Interrupt;
use scars::khal::{MAX_INTERRUPT_PRIORITY, pend_interrupt};
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};

const STACK_SIZE: usize = 16384;

const IRQ_PRIORITY: Priority = Priority::interrupt(MAX_INTERRUPT_PRIORITY);
const CEILING: Priority = IRQ_PRIORITY;
const CHECKER_PRIORITY: Priority = Priority::thread(1);

/// How long the thread stays in the section after pending the interrupt.
const SPIN: Duration = Duration::from_millis(2);

static INSIDE: AtomicBool = AtomicBool::new(false);
static IRQ_RAN: AtomicBool = AtomicBool::new(false);
static RAN_INSIDE: AtomicBool = AtomicBool::new(false);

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
            if INSIDE.load(Ordering::SeqCst) {
                RAN_INSIDE.store(true, Ordering::SeqCst);
            }
            IRQ_RAN.store(true, Ordering::SeqCst);
        })
        .enable();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            CoreCeilingLock::<CEILING>::with(|_| {
                INSIDE.store(true, Ordering::SeqCst);
                pend_interrupt(Interrupt::IRQ0 as u16);
                let deadline = Instant::now() + SPIN;
                while Instant::now() < deadline {
                    core::hint::spin_loop();
                }
                INSIDE.store(false, Ordering::SeqCst);
            });
            scars::delay(Duration::from_millis(5));
            assert!(IRQ_RAN.load(Ordering::SeqCst));
            assert!(!RAN_INSIDE.load(Ordering::SeqCst));
            scars_test::test_succeed()
        })
        .start();
}
