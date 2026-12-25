//! An interrupt that preempts a thread with an active floating-point
//! context, whose stack pointer leaves the interrupt's extended exception
//! frame no room above the thread's stack guard, faults through the
//! guard, `MSTKERR` in CFSR, and writes nothing below it. A canary
//! directly below the thread's `Stack` keeps its pattern.
//!
//! The thread executes a floating-point instruction, which sets
//! `CONTROL.FPCA`, moves `sp` to 40 bytes above its guard's top and pends
//! an interrupt. The extended frame is 104 bytes, its basic part at its
//! low end: R0 to xPSR land from 64 bytes below the guard's top. A khal
//! without an MPU guard of thread stacks, or without a floating-point
//! unit, skips the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars_khal::CoreController;
use scars_test::stack;

type Hal = scars::khal::HAL;

/// An interrupt number every khal accepts and none takes for the
/// kernel.
const LINE: u16 = 2;

/// The thread's `sp` above its guard's top while the interrupt stacks.
const SP_ABOVE_GUARD: usize = 40;

/// Iterations the thread waits for the interrupt.
const SPINS: u32 = 1_000_000;

const PATTERN: u32 = 0xa5a5_5a5a;

/// Words of the canary: the extended frame's 104 bytes rounded up to
/// words, more than a frame can write below a guard.
const CANARY_WORDS: usize = 32;

/// A canary and directly above it the thread's `Stack`, whose guard is
/// at its low end. `Stack`'s alignment places it at the canary's end.
#[repr(C)]
struct Area {
    canary: [AtomicU32; CANARY_WORDS],
    stack: Stack<{ stack::SMALL }>,
}

static AREA: Area = Area {
    canary: [const { AtomicU32::new(PATTERN) }; CANARY_WORDS],
    stack: Stack::new(),
};

/// The top of the thread's guard, the low end of its stack proper.
static GUARD_TOP: AtomicUsize = AtomicUsize::new(0);

/// Whether the interrupt's handler ran.
static IRQ_RAN: AtomicBool = AtomicBool::new(false);

type IrqF = impl InterruptHandlerFn;
static IRQ: InterruptHandler<{ Priority::interrupt(1) }, IrqF> = InterruptHandler::new();

type FpF = impl ThreadFn;
static FP: Thread<{ Priority::thread(1) }, FpF> = Thread::new("fp");

/// Whether the khal guards thread stacks with an MPU region on a core
/// with a floating-point unit.
const CHECKED: bool = cfg!(all(
    any(
        feature = "khal-stm32f4",
        feature = "khal-stm32h7",
        feature = "khal-nrf52840"
    ),
    target_feature = "fpregs"
));

#[cfg(all(
    any(
        feature = "khal-stm32f4",
        feature = "khal-stm32h7",
        feature = "khal-nrf52840"
    ),
    target_feature = "fpregs"
))]
mod fp {
    use scars_khal::FaultReport;

    /// CFSR's `MSTKERR`: a MemManage fault of an exception's stacking.
    const CFSR_MSTKERR: u32 = 1 << 4;

    /// Whether `report` holds a MemManage fault of an exception's
    /// stacking.
    pub fn is_stacking(report: &FaultReport<'_, super::Hal>) -> bool {
        let cfsr = report.hardware.map_or(0, |fault| fault.cfsr);
        scars::println!("fault: cfsr {:#x}", cfsr);
        cfsr & CFSR_MSTKERR != 0
    }

    /// `NVIC_ISPR0`: each set-pending register covers 32 IRQs.
    const NVIC_ISPR: usize = 0xE000_E200;

    /// The set-pending register of `line` and its bit there.
    pub fn ispr(line: u16) -> (usize, u32) {
        (NVIC_ISPR + 4 * (line as usize / 32), 1 << (line % 32))
    }

    /// Execute `vmov s0, r0`, run with `sp` at `sp`, write `bit` to
    /// `ispr`, and count `spins` down; restore `sp` and return. The loop
    /// touches no memory.
    #[unsafe(naked)]
    pub extern "C" fn pend_with_sp(sp: usize, spins: u32, ispr: usize, bit: u32) {
        core::arch::naked_asm!(
            "vmov s0, r0",
            "mov r12, sp",
            "mov sp, r0",
            "str r3, [r2]",
            "dsb",
            "isb",
            "1:",
            "subs r1, r1, #1",
            "bne 1b",
            "mov sp, r12",
            "bx lr",
        )
    }
}

/// A khal without an MPU guard of thread stacks or a floating-point unit
/// runs none of these.
#[cfg(not(all(
    any(
        feature = "khal-stm32f4",
        feature = "khal-stm32h7",
        feature = "khal-nrf52840"
    ),
    target_feature = "fpregs"
)))]
mod fp {
    use scars_khal::FaultReport;

    pub fn is_stacking(_report: &FaultReport<'_, super::Hal>) -> bool {
        false
    }

    pub fn ispr(_line: u16) -> (usize, u32) {
        (0, 0)
    }

    pub extern "C" fn pend_with_sp(_sp: usize, _spins: u32, _ispr: usize, _bit: u32) {}
}

/// Print each canary word that lost its pattern; `true` when none did.
fn canary_intact() -> bool {
    let mut intact = true;
    for (index, word) in AREA.canary.iter().enumerate() {
        let value = word.load(Ordering::Relaxed);
        if value != PATTERN {
            scars::println!(
                "canary word {} at {:#x}: {:#x}",
                index,
                word.as_ptr() as usize,
                value
            );
            intact = false;
        }
    }
    intact
}

#[scars::init]
#[define_opaque(IrqF, FpF)]
fn init() {
    if !CHECKED {
        scars::println!("the khal has no MPU guard of thread stacks on an FPU");
        scars_test::test_succeed();
    }
    set_fault_hook(|report| {
        if !canary_intact() {
            scars::println!("the exception frame went below the guard");
            scars_test::test_fail();
        }
        if !fp::is_stacking(report) {
            scars::println!("a fault other than the stacking into the guard");
            scars_test::test_fail();
        }
        scars_test::test_succeed()
    });

    let stack = AREA.stack.init();
    let guard_top = stack.bottom_ptr() as usize - stack.size();
    let guard = <Hal as CoreController>::STACK_GUARD_SIZE.unwrap_or(0);
    let canary_end = AREA.canary.as_ptr_range().end as usize;
    if guard_top - guard != canary_end {
        scars::println!(
            "the guard's base at {:#x}, the canary's end at {:#x}",
            guard_top - guard,
            canary_end
        );
        scars_test::test_fail();
    }
    GUARD_TOP.store(guard_top, Ordering::Relaxed);

    IRQ.init(LINE)
        .attach(|| IRQ_RAN.store(true, Ordering::Relaxed))
        .enable();

    let _ = FP
        .init(stack)
        .attach(|| {
            let (ispr, bit) = fp::ispr(LINE);
            fp::pend_with_sp(
                GUARD_TOP.load(Ordering::Relaxed) + SP_ABOVE_GUARD,
                SPINS,
                ispr,
                bit,
            );
            if !canary_intact() {
                scars::println!("the exception frame went below the guard without a fault");
            } else if IRQ_RAN.load(Ordering::Relaxed) {
                scars::println!("the interrupt returned without a fault");
            } else {
                scars::println!("the interrupt did not preempt the thread");
            }
            scars_test::test_fail()
        })
        .start();
}
