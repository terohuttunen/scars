//! An interrupt pended again while its handler runs runs again once the
//! handler returns. The handler pends its own interrupt on its first
//! run; `init` waits a bounded time for the second run.
//!
//! The interrupt is one software can pend: IRQ0 on the simulator,
//! `SW0_IRQ` on the RP2350, `SWI0_EGU0` on the nRF52840.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::time::{Duration, Instant};

const IRQ_PRIORITY: Priority = Priority::interrupt(1);

/// How long `init` waits for the second run.
const WAIT: Duration = Duration::from_millis(10);

static RUNS: AtomicU32 = AtomicU32::new(0);

#[cfg(feature = "khal-sim")]
mod irq {
    use scars::khal::pac::Interrupt;

    pub const NUMBER: u16 = Interrupt::IRQ0 as u16;

    pub fn pend() {
        scars::khal::pend_interrupt(NUMBER);
    }
}

#[cfg(feature = "khal-rp2350")]
mod irq {
    use scars::khal::pac::Interrupt;

    pub const NUMBER: u16 = Interrupt::SW0_IRQ as u16;

    /// `NVIC_ISPR0`: each set-pending register covers 32 IRQs.
    const NVIC_ISPR: usize = 0xE000_E200;

    pub fn pend() {
        let ispr = (NVIC_ISPR + 4 * (NUMBER as usize / 32)) as *mut u32;
        // SAFETY: a write-one-to-set register; the write sets the
        // pending state of `NUMBER` alone.
        unsafe { core::ptr::write_volatile(ispr, 1 << (NUMBER % 32)) };
    }
}

#[cfg(feature = "khal-nrf52840")]
mod irq {
    use scars::khal::pac::{Interrupt, NVIC};

    pub const NUMBER: u16 = Interrupt::SWI0_EGU0 as u16;

    pub fn pend() {
        NVIC::pend(Interrupt::SWI0_EGU0);
    }
}

type IrqF = impl InterruptHandlerFn;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();

#[scars::init]
#[define_opaque(IrqF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    IRQ_HANDLER
        .init(irq::NUMBER)
        .attach(|| {
            if RUNS.fetch_add(1, Ordering::SeqCst) == 0 {
                irq::pend();
            }
        })
        .enable();

    irq::pend();
    let deadline = Instant::now() + WAIT;
    while RUNS.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        core::hint::spin_loop();
    }
    scars::println!("handler runs: {}", RUNS.load(Ordering::SeqCst));
    assert_eq!(RUNS.load(Ordering::SeqCst), 2);
    scars_test::test_succeed()
}
