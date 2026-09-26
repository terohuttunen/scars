//! An interrupt above a running handler's priority preempts it: IRQ0's
//! handler pends IRQ1, at a higher priority, and spins until IRQ1's
//! handler has run or a bound elapses; IRQ1's handler runs inside the
//! spin.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, Ordering};

const LOW_PRIORITY: Priority = Priority::interrupt(1);
const HIGH_PRIORITY: Priority = Priority::interrupt(3);

/// How long the low handler waits for the high one.
const SPIN: core::time::Duration = core::time::Duration::from_millis(100);

type LowF = impl InterruptHandlerFn;
type HighF = impl InterruptHandlerFn;

static LOW: InterruptHandler<LOW_PRIORITY, LowF> = InterruptHandler::new();
static HIGH: InterruptHandler<HIGH_PRIORITY, HighF> = InterruptHandler::new();

static HIGH_RAN: AtomicBool = AtomicBool::new(false);
static NESTED: AtomicBool = AtomicBool::new(false);

#[scars::init]
#[define_opaque(LowF, HighF)]
fn init() {
    HIGH.init(Interrupt::IRQ1 as u16)
        .attach(|| HIGH_RAN.store(true, Ordering::SeqCst))
        .enable();
    LOW.init(Interrupt::IRQ0 as u16)
        .attach(|| {
            pend_interrupt(Interrupt::IRQ1 as u16);
            let start = std::time::Instant::now();
            while !HIGH_RAN.load(Ordering::SeqCst) && start.elapsed() < SPIN {}
            NESTED.store(HIGH_RAN.load(Ordering::SeqCst), Ordering::SeqCst);
        })
        .enable();

    std::thread::Builder::new()
        .name("pender".into())
        .spawn(|| {
            std::thread::sleep(core::time::Duration::from_millis(20));
            pend_interrupt(Interrupt::IRQ0 as u16);
            std::thread::sleep(SPIN * 2);
            assert!(NESTED.load(Ordering::SeqCst), "IRQ1 did not preempt IRQ0");
            scars_test::test_succeed()
        })
        .expect("pender thread spawn");
}
