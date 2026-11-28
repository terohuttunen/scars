//! A CPU fault in a thread, an undefined instruction, reaches the
//! kernel's fault path through the khal's fault vector, with the khal's
//! record of the fault. Exercises the fault hook: the expected fault at
//! the address of the instruction ends the test successfully, and a
//! thread running on past the instruction fails it. The sim has no fault
//! vectors; there the test passes without faulting.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

use scars::Stack;
#[cfg(any(target_arch = "arm", target_arch = "riscv32", target_arch = "xtensa"))]
use scars::fault::{FaultCode, domain};
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

/// A UsageFault, exception 6, from the UsageFault handler the khal
/// enables.
#[cfg(all(target_arch = "arm", not(feature = "khal-stm32f0")))]
const EXPECTED: FaultCode = FaultCode::new(domain::CORTEX_M_EXCEPTION, 6);
/// A HardFault, exception 3: ARMv6-M takes every fault as HardFault.
#[cfg(feature = "khal-stm32f0")]
const EXPECTED: FaultCode = FaultCode::new(domain::CORTEX_M_EXCEPTION, 3);
/// An illegal instruction, `mcause` 2.
#[cfg(target_arch = "riscv32")]
const EXPECTED: FaultCode = FaultCode::new(domain::RISCV_EXCEPTION, 2);
/// An illegal instruction, `EXCCAUSE` 0.
#[cfg(target_arch = "xtensa")]
const EXPECTED: FaultCode = FaultCode::new(domain::XTENSA_EXCEPTION, 0);

/// An undefined instruction at the function's address.
#[cfg(target_arch = "arm")]
#[unsafe(naked)]
extern "C" fn undefined_instruction() -> ! {
    core::arch::naked_asm!("udf #0")
}

/// An undefined instruction at the function's address.
#[cfg(target_arch = "riscv32")]
#[unsafe(naked)]
extern "C" fn undefined_instruction() -> ! {
    core::arch::naked_asm!("unimp")
}

/// An illegal instruction at the function's address.
#[cfg(target_arch = "xtensa")]
#[unsafe(naked)]
extern "C" fn undefined_instruction() -> ! {
    core::arch::naked_asm!("ill")
}

type FaulterF = impl ThreadFn;

static FAULTER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static FAULTER: Thread<{ Priority::thread(1) }, FaulterF> = Thread::new("faulter");

#[scars::init]
#[define_opaque(FaulterF)]
fn init() {
    #[cfg(any(target_arch = "arm", target_arch = "riscv32", target_arch = "xtensa"))]
    scars::set_fault_hook(|report| {
        if report.error.code() != EXPECTED {
            scars_test::expect_fault(report, EXPECTED)
        }
        // The Thumb bit of the function's address is not part of the
        // instruction's.
        let address = undefined_instruction as *const () as usize & !1;
        #[cfg(all(target_arch = "arm", not(feature = "khal-stm32f0")))]
        let pc = report
            .hardware
            .and_then(|fault| fault.frame)
            .map(|frame| frame.pc as usize);
        #[cfg(feature = "khal-stm32f0")]
        let pc = report.hardware.map(|fault| fault.frame.pc as usize);
        #[cfg(target_arch = "riscv32")]
        let pc = report.hardware.map(|fault| fault.mepc);
        #[cfg(target_arch = "xtensa")]
        let pc = report.hardware.map(|fault| fault.pc as usize);
        if pc != Some(address) {
            scars::println!("fault at {:?}, instruction at {:#x}", pc, address);
            scars_test::test_fail()
        }
        scars_test::test_succeed()
    });

    FAULTER
        .init(FAULTER_STACK.init())
        .attach(|| {
            #[cfg(any(target_arch = "arm", target_arch = "riscv32", target_arch = "xtensa"))]
            undefined_instruction();
            #[cfg(not(any(
                target_arch = "arm",
                target_arch = "riscv32",
                target_arch = "xtensa"
            )))]
            scars_test::test_succeed();
            #[allow(unreachable_code)]
            scars_test::test_fail()
        })
        .start();
}
