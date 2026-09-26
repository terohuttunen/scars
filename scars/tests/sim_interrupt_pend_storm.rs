//! A host thread pends IRQ0 without pause while the RTOS thread drains
//! it. Each pend raises the interrupt signal, which can arrive while a
//! drain is between finding IRQ0 pending and claiming it; the claim
//! still finds the interrupt it was entered for.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};

const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

/// How long the host thread pends; the drains its pends race are what
/// the test exercises.
const STORM: core::time::Duration = core::time::Duration::from_secs(1);

type HandlerF = impl InterruptHandlerFn;

static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();
static RUNS: AtomicU32 = AtomicU32::new(0);

#[scars::init]
#[define_opaque(HandlerF)]
fn init() {
    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| {
            RUNS.fetch_add(1, Ordering::Relaxed);
        })
        .enable();

    std::thread::Builder::new()
        .name("pender".into())
        .spawn(|| {
            let start = std::time::Instant::now();
            while start.elapsed() < STORM {
                pend_interrupt(Interrupt::IRQ0 as u16);
            }
            // The last pend's drain.
            std::thread::sleep(core::time::Duration::from_millis(50));
            assert!(RUNS.load(Ordering::Relaxed) > 0);
            scars_test::test_succeed()
        })
        .expect("pender thread spawn");
}
