//! A CPU fault in a thread, an undefined instruction, reaches the
//! kernel's fault path through the khal's fault vector. Exercises the
//! fault hook: the fault ends the test successfully, and a thread
//! running on past the instruction fails it. The sim has no fault
//! vectors; there the test passes without faulting.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

type FaulterF = impl ThreadFn;

static FAULTER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static FAULTER: Thread<{ Priority::thread(1) }, FaulterF> = Thread::new("faulter");

#[scars::init]
#[define_opaque(FaulterF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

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
