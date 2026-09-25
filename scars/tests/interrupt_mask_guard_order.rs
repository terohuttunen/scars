//! Guards that mask interrupts, dropped in acquisition order. While any
//! of them is still held, interrupts stay masked: an IRQ pended in that
//! window runs once the last guard drops.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::sync::{Guarded, InterruptMutex, SpinLock};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};

const STACK_SIZE: usize = 16384;

const IRQ_PRIORITY: Priority = Priority::interrupt(1);
const RUNNER_PRIORITY: Priority = Priority::thread(1);

static FIRST: Guarded<u32, SpinLock> = Guarded::new(0);
static SECOND: Guarded<u32, SpinLock> = Guarded::new(0);
static SHARED: InterruptMutex<u32> = InterruptMutex::new(0);

/// Set while the last guard of a phase is held.
static HELD: AtomicBool = AtomicBool::new(false);
static PREEMPTED: AtomicBool = AtomicBool::new(false);
static IRQ_RUNS: AtomicU32 = AtomicU32::new(0);

type IrqF = impl InterruptHandlerFn;
type RunnerF = impl ThreadFn;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

/// Pend the IRQ with the last guard held, and give it time to run.
fn pend_while_held() {
    HELD.store(true, Ordering::SeqCst);
    pend_interrupt(Interrupt::IRQ0 as u16);
    let until = Instant::now() + Duration::from_millis(2);
    while Instant::now() < until {}
    HELD.store(false, Ordering::SeqCst);
}

#[scars::init]
#[define_opaque(IrqF, RunnerF)]
fn init() {
    IRQ_HANDLER
        .init(Interrupt::IRQ0 as u16)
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
            // Two spin locks, hand over hand.
            let first = FIRST.lock();
            let second = SECOND.lock();
            drop(first);
            pend_while_held();
            drop(second);
            scars::delay(Duration::from_millis(5));
            assert_eq!(IRQ_RUNS.load(Ordering::SeqCst), 1);
            assert!(!PREEMPTED.load(Ordering::SeqCst));

            // A spin lock, then an interrupt mutex.
            let first = FIRST.lock();
            let shared = SHARED.lock();
            drop(first);
            pend_while_held();
            drop(shared);
            scars::delay(Duration::from_millis(5));
            assert_eq!(IRQ_RUNS.load(Ordering::SeqCst), 2);
            assert!(!PREEMPTED.load(Ordering::SeqCst));

            scars_test::test_succeed()
        })
        .start();
}
