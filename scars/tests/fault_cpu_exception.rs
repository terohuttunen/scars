//! A CPU fault in a thread, an undefined instruction, reaches the
//! kernel's fault path through the khal's fault vector. Exercises the
//! fault hook: the expected fault ends the test successfully, and a
//! thread running on past the instruction fails it. The sim has no
//! fault vectors; there the test passes without faulting.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
#[cfg(any(target_arch = "arm", target_arch = "riscv32"))]
use scars::fault::{FaultCode, domain};
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

/// A HardFault, exception 3: the khals leave UsageFault disabled, so the
/// undefined instruction escalates.
#[cfg(target_arch = "arm")]
const EXPECTED: FaultCode = FaultCode::new(domain::CORTEX_M_EXCEPTION, 3);
/// An illegal instruction, `mcause` 2.
#[cfg(target_arch = "riscv32")]
const EXPECTED: FaultCode = FaultCode::new(domain::RISCV_EXCEPTION, 2);

type FaulterF = impl ThreadFn;

static FAULTER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static FAULTER: Thread<{ Priority::thread(1) }, FaulterF> = Thread::new("faulter");

#[scars::init]
#[define_opaque(FaulterF)]
fn init() {
    #[cfg(any(target_arch = "arm", target_arch = "riscv32"))]
    scars::set_fault_hook(|info| scars_test::expect_fault(info, EXPECTED));

    FAULTER
        .init(FAULTER_STACK.init())
        .attach(|| {
            // SAFETY: the instruction traps into the fault vector, whose
            // report through the fault hook ends the test.
            #[cfg(target_arch = "arm")]
            unsafe {
                core::arch::asm!("udf #0")
            };
            // SAFETY: as for `udf`.
            #[cfg(target_arch = "riscv32")]
            unsafe {
                core::arch::asm!("unimp")
            };
            #[cfg(not(any(target_arch = "arm", target_arch = "riscv32")))]
            scars_test::test_succeed();
            #[allow(unreachable_code)]
            scars_test::test_fail()
        })
        .start();
}
