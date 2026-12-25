//! A push from an interrupt handler that crosses into the main stack's
//! guard, with the fault's frame stacked above the guard, faults on the
//! guard without a stacking fault: `DACCVIOL` with MMFAR in the guard.
//! The fault runs on the top of the main stack, and the fault hook
//! reads the push's address as the frame's pc. A thread pends the
//! interrupt. A khal without an MPU guard of the main stack skips the
//! test.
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

type PushF = impl InterruptHandlerFn;
static PUSH: InterruptHandler<{ Priority::interrupt(1) }, PushF> = InterruptHandler::new();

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
    use core::hint::black_box;
    use scars_khal::FaultReport;

    unsafe extern "C" {
        /// The base of the main stack's MPU guard.
        static _stack_end: u8;
        /// The push of `push_at`.
        static interrupt_stack_guard_push_push: u8;
    }

    /// The size of the main stack's guard, `MAIN_STACK_GUARD_SIZE` of
    /// `scars-arch-cortex-m`.
    const SIZE: usize = 256;
    /// CFSR's `DACCVIOL`: a data access violated the MPU.
    const CFSR_DACCVIOL: u32 = 1 << 1;
    /// CFSR's `MSTKERR`: the stacking of an exception frame violated the
    /// MPU.
    const CFSR_MSTKERR: u32 = 1 << 4;

    /// The SP 32 bytes above the main stack's guard.
    pub fn push_sp() -> usize {
        &raw const _stack_end as usize + SIZE + 32
    }

    /// Push nine registers, 36 bytes, with SP at `sp`; a fault exception
    /// stacks its 32-byte frame from `sp` down.
    #[unsafe(naked)]
    pub extern "C" fn push_at(_sp: usize) -> ! {
        core::arch::naked_asm!(
            "mov sp, r0",
            ".global interrupt_stack_guard_push_push",
            "interrupt_stack_guard_push_push:",
            "push.w {{r4-r11, lr}}",
            "udf #0",
        )
    }

    /// Whether `report` holds the push of `push_at` faulting on the guard:
    /// `DACCVIOL` without `MSTKERR`, MMFAR in the guard, and a frame whose
    /// pc is the push; and whether the fault path runs above the guard by
    /// more than its size. Prints the report's registers when it does not.
    pub fn reports_push(report: &FaultReport<'_, super::Hal>) -> bool {
        let local = black_box(0u32);
        let fault_path = &raw const local as usize;
        let guard = &raw const _stack_end as usize;
        let push = &raw const interrupt_stack_guard_push_push as usize;
        let fault = report.hardware;
        let pc = fault
            .and_then(|fault| fault.frame)
            .map_or(0, |frame| frame.pc as usize);
        let cfsr = fault.map_or(0, |fault| fault.cfsr);
        let mmfar = fault
            .and_then(|fault| fault.mmfar)
            .map_or(0, |mmfar| mmfar as usize);
        if cfsr & (CFSR_DACCVIOL | CFSR_MSTKERR) == CFSR_DACCVIOL
            && (guard..guard + SIZE).contains(&mmfar)
            && pc == push
            && fault_path >= guard + 2 * SIZE
        {
            return true;
        }
        scars::println!(
            "fault at {:#x}, push at {:#x}, cfsr {:#x}, mmfar {:#x}, fault path at {:#x}",
            pc,
            push,
            cfsr,
            mmfar,
            fault_path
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

    pub fn push_sp() -> usize {
        0
    }

    pub fn push_at(_sp: usize) -> ! {
        scars_test::test_fail()
    }

    pub fn reports_push(_report: &FaultReport<'_, super::Hal>) -> bool {
        false
    }

    pub fn pend(_line: u16) {}
}

#[scars::init]
#[define_opaque(PushF, PenderF)]
fn init() {
    if !CHECKED {
        scars::println!("the khal has no MPU guard of the main stack");
        scars_test::test_succeed();
    }
    set_fault_hook(|report| {
        if guard::reports_push(report) {
            scars_test::test_succeed()
        }
        scars_test::test_fail()
    });

    PUSH.init(LINE)
        .attach(|| guard::push_at(guard::push_sp()))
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
