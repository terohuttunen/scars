//! A store into the main stack's guard from an interrupt handler near
//! the top of the main stack, with the stack's frames intact, reports the
//! store's frame: the fault hook reads the store's address as the frame's
//! pc. The handler stores with MSP `STORE_DEPTH` bytes below the main
//! stack's top, or at its caller's SP where that lies lower; the frame
//! then lies within the bytes `fault_exception`'s frame takes from the
//! stack's top. A thread pends the interrupt, so the handler runs from
//! the top of the main stack. A khal without an MPU guard of the main
//! stack skips the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

type Hal = scars::khal::HAL;

/// An interrupt number every khal accepts and none takes for the
/// kernel.
const LINE: u16 = 2;

type StoreF = impl InterruptHandlerFn;
static STORE: InterruptHandler<{ Priority::interrupt(1) }, StoreF> = InterruptHandler::new();

type PenderF = impl ThreadFn;
static PENDER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static PENDER: Thread<{ Priority::thread(1) }, PenderF> = Thread::new("pender");

/// Whether the khal guards its main stack with an MPU region.
const CHECKED: bool = cfg!(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840"
));

#[cfg(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840"
))]
mod guard {
    use scars_khal::FaultReport;

    unsafe extern "C" {
        /// The base of the main stack's MPU guard.
        static _stack_end: u8;
        /// The top of the main stack.
        static _stack_start: u8;
        /// The store of `store_with_sp`.
        static interrupt_guard_store_frame_store: u8;
    }

    /// The distance of MSP below the main stack's top at the store.
    const STORE_DEPTH: usize = 104;

    /// An address inside the main stack's guard.
    pub fn address() -> usize {
        &raw const _stack_end as usize + 16
    }

    /// The SP `STORE_DEPTH` bytes below the main stack's top.
    pub fn store_sp() -> usize {
        &raw const _stack_start as usize - STORE_DEPTH
    }

    /// Store r0 to `address`, with SP at `sp` where `sp` lies at or below
    /// the caller's SP, at the caller's SP otherwise. Returns when the
    /// store does not fault.
    #[unsafe(naked)]
    pub extern "C" fn store_with_sp(_address: usize, _sp: usize) {
        core::arch::naked_asm!(
            "mov r2, sp",
            "cmp r1, r2",
            "bhi 1f",
            "mov sp, r1",
            "1:",
            ".global interrupt_guard_store_frame_store",
            "interrupt_guard_store_frame_store:",
            "str r0, [r0]",
            "mov sp, r2",
            "bx lr",
        )
    }

    /// Whether `report` holds a frame whose pc is the store of
    /// `store_with_sp`. Prints the report's registers when it does not.
    pub fn reports_store(report: &FaultReport<'_, super::Hal>) -> bool {
        let store = &raw const interrupt_guard_store_frame_store as usize;
        let fault = report.hardware;
        let frame = fault.and_then(|fault| fault.frame);
        let pc = frame.map_or(0, |frame| frame.pc as usize);
        if pc == store {
            return true;
        }
        scars::println!(
            "fault at {:#x}, store at {:#x}, lr {:#x}, cfsr {:#x}, mmfar {:#x}",
            pc,
            store,
            frame.map_or(0, |frame| frame.lr),
            fault.map_or(0, |fault| fault.cfsr),
            fault.and_then(|fault| fault.mmfar).unwrap_or(0)
        );
        false
    }

    /// `NVIC_ISPR0`: each set-pending register covers 32 IRQs.
    const NVIC_ISPR: usize = 0xE000_E200;

    /// Pend interrupt `line`.
    pub fn pend(line: u16) {
        let ispr = (NVIC_ISPR + 4 * (line as usize / 32)) as *mut u32;
        // SAFETY: a write-one-to-set register; the write sets the pending
        // state of `line` alone.
        unsafe { core::ptr::write_volatile(ispr, 1 << (line % 32)) };
    }
}

/// A khal without an MPU guard of the main stack runs none of these.
#[cfg(not(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840"
)))]
mod guard {
    use scars_khal::FaultReport;

    pub fn address() -> usize {
        0
    }

    pub fn store_sp() -> usize {
        0
    }

    pub fn store_with_sp(_address: usize, _sp: usize) {}

    pub fn reports_store(_report: &FaultReport<'_, super::Hal>) -> bool {
        false
    }

    pub fn pend(_line: u16) {}
}

#[scars::init]
#[define_opaque(StoreF, PenderF)]
fn init() {
    if !CHECKED {
        scars::println!("the khal has no MPU guard of the main stack");
        scars_test::test_succeed();
    }
    set_fault_hook(|report| {
        if guard::reports_store(report) {
            scars_test::test_succeed()
        }
        scars_test::test_fail()
    });

    STORE
        .init(LINE)
        .attach(|| {
            guard::store_with_sp(guard::address(), guard::store_sp());
            scars::println!("the store did not fault");
            scars_test::test_fail()
        })
        .enable();

    let _ = PENDER
        .init(PENDER_STACK.init())
        .attach(|| {
            guard::pend(LINE);
            scars::delay(Duration::from_millis(1000));
            scars::println!("the interrupt handler did not run");
            scars_test::test_fail()
        })
        .start();
}
