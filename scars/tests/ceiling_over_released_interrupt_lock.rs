//! An interrupt lock and an interrupt-ceiling section, released out of
//! order, as guards may be. Whichever of the two is still held masks
//! the interrupts at or below the ceiling: one pended while it is held
//! runs once it is released.
//!
//! - The lock is taken, the section entered, and the lock released
//!   inside the section.
//! - The lock is taken inside the section and held past its end.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::HAL;
use scars::khal::pac::{Interrupt, NVIC};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::sync::{CeilingLock, InterruptLock};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_khal::InterruptController;
use scars_test::stack;

const IRQ_PRIORITY: Priority = Priority::interrupt(1);
const CEILING: Priority = Priority::interrupt(1);
const RUNNER_PRIORITY: Priority = Priority::thread(1);

/// A line nothing else drives, pended through the NVIC.
#[cfg(feature = "khal-stm32f0")]
const IRQ: Interrupt = Interrupt::EXTI0_1;
#[cfg(feature = "khal-nrf52840")]
const IRQ: Interrupt = Interrupt::SWI0_EGU0;
#[cfg(not(any(feature = "khal-stm32f0", feature = "khal-nrf52840")))]
const IRQ: Interrupt = Interrupt::EXTI0;

static LOCK: InterruptLock = InterruptLock::new();

/// Set while the IRQ is pended with the lock or the section held.
static HELD: AtomicBool = AtomicBool::new(false);
static PREEMPTED: AtomicBool = AtomicBool::new(false);
static IRQ_RUNS: AtomicU32 = AtomicU32::new(0);

type IrqF = impl InterruptHandlerFn;
type RunnerF = impl ThreadFn;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static RUNNER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

/// Pend the IRQ and give it time to run.
fn pend_while_held() {
    HELD.store(true, Ordering::SeqCst);
    NVIC::pend(IRQ);
    let until = Instant::now() + Duration::from_millis(2);
    while Instant::now() < until {}
    HELD.store(false, Ordering::SeqCst);
}

/// Phase `phase` left interrupts unmasked, and the IRQ it pended ran
/// once, after the phase.
fn check_phase(phase: u32) {
    if PREEMPTED.load(Ordering::SeqCst) {
        scars::println!("phase {}: the IRQ ran while masked", phase);
        scars_test::test_fail()
    }
    if !<HAL as InterruptController>::interrupt_status() {
        scars::println!(
            "phase {}: interrupts stay masked after both releases",
            phase
        );
        scars_test::test_fail()
    }
    scars::delay(Duration::from_millis(5));
    assert_eq!(IRQ_RUNS.load(Ordering::SeqCst), phase);
}

#[scars::init]
#[define_opaque(IrqF, RunnerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    IRQ_HANDLER
        .init(IRQ as u16)
        .attach(|| {
            if HELD.load(Ordering::SeqCst) {
                PREEMPTED.store(true, Ordering::SeqCst);
            }
            IRQ_RUNS.fetch_add(1, Ordering::SeqCst);
        })
        .enable();

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let guard = LOCK.lock();
            CeilingLock::<CEILING>::with(|_| {
                drop(guard);
                pend_while_held();
            });
            check_phase(1);

            let guard = CeilingLock::<CEILING>::with(|_| LOCK.lock());
            pend_while_held();
            drop(guard);
            check_phase(2);

            scars_test::test_succeed()
        })
        .start();
}
