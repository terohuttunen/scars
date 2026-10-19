//! With `tracing`, the kernel calls the interrupt trace hooks around
//! every interrupt it dispatches: `isr_enter` before the handler runs,
//! and `isr_exit`, or `isr_exit_to_scheduler` when the interrupt leaves
//! a reschedule pending, after it returns.
//!
//! - The checker (1) pends IRQ0, whose handler records the interrupt
//!   depth the hooks report while it runs.
//! - The checker delays, which the kernel alarm ends with a reschedule.
//! - Back in thread context, every enter has its exit, and the alarm's
//!   exit went to the scheduler.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::ThreadRef;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::kernel::exception::set_fault_hook;
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

/// `isr_enter` calls.
static ENTERS: AtomicU32 = AtomicU32::new(0);
/// `isr_exit` calls.
static EXITS: AtomicU32 = AtomicU32::new(0);
/// `isr_exit_to_scheduler` calls.
static EXITS_TO_SCHEDULER: AtomicU32 = AtomicU32::new(0);
/// Enters less exits: the interrupts in progress by the hooks' count.
static DEPTH: AtomicI32 = AtomicI32::new(0);
/// `DEPTH` as IRQ0's handler saw it; -1 until the handler runs.
static DEPTH_IN_HANDLER: AtomicI32 = AtomicI32::new(-1);

#[scars::trace_isr_enter]
fn isr_enter() {
    ENTERS.fetch_add(1, Ordering::SeqCst);
    DEPTH.fetch_add(1, Ordering::SeqCst);
}

#[scars::trace_isr_exit]
fn isr_exit() {
    EXITS.fetch_add(1, Ordering::SeqCst);
    DEPTH.fetch_sub(1, Ordering::SeqCst);
}

#[scars::trace_isr_exit_to_scheduler]
fn isr_exit_to_scheduler() {
    EXITS_TO_SCHEDULER.fetch_add(1, Ordering::SeqCst);
    DEPTH.fetch_sub(1, Ordering::SeqCst);
}

#[scars::trace_thread_new]
fn thread_new(_thread: ThreadRef) {}

#[scars::trace_thread_exec_begin]
fn thread_exec_begin(_thread: ThreadRef) {}

#[scars::trace_thread_exec_end]
fn thread_exec_end(_thread: ThreadRef) {}

#[scars::trace_thread_ready_begin]
fn thread_ready_begin(_thread: ThreadRef) {}

#[scars::trace_thread_ready_end]
fn thread_ready_end(_thread: ThreadRef) {}

#[scars::trace_system_idle]
fn system_idle() {}

type HandlerF = impl InterruptHandlerFn;
type CheckerF = impl ThreadFn;

static HANDLER: InterruptHandler<{ Priority::interrupt(3) }, HandlerF> = InterruptHandler::new();
static CHECKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static CHECKER: Thread<{ Priority::thread(1) }, CheckerF> = Thread::new("checker");

fn fail(what: &str) -> ! {
    scars::printkln!(
        "{}: enters {} exits {} to scheduler {} depth {} in handler {}",
        what,
        ENTERS.load(Ordering::SeqCst),
        EXITS.load(Ordering::SeqCst),
        EXITS_TO_SCHEDULER.load(Ordering::SeqCst),
        DEPTH.load(Ordering::SeqCst),
        DEPTH_IN_HANDLER.load(Ordering::SeqCst)
    );
    scars_test::test_fail()
}

#[scars::init]
#[define_opaque(HandlerF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| {
            DEPTH_IN_HANDLER.store(DEPTH.load(Ordering::SeqCst), Ordering::SeqCst);
        })
        .enable();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            pend_interrupt(Interrupt::IRQ0 as u16);
            for _ in 0..100 {
                if DEPTH_IN_HANDLER.load(Ordering::SeqCst) >= 0 {
                    break;
                }
                scars::delay(Duration::from_millis(1));
            }
            if DEPTH_IN_HANDLER.load(Ordering::SeqCst) < 1 {
                fail("IRQ0's handler ran outside an enter");
            }

            let to_scheduler = EXITS_TO_SCHEDULER.load(Ordering::SeqCst);
            scars::delay(Duration::from_millis(5));
            if EXITS_TO_SCHEDULER.load(Ordering::SeqCst) == to_scheduler {
                fail("the alarm that ended the delay did not exit to the scheduler");
            }

            if DEPTH.load(Ordering::SeqCst) != 0
                || ENTERS.load(Ordering::SeqCst)
                    != EXITS.load(Ordering::SeqCst) + EXITS_TO_SCHEDULER.load(Ordering::SeqCst)
            {
                fail("an enter without its exit");
            }
            scars_test::test_succeed()
        })
        .start();
}
