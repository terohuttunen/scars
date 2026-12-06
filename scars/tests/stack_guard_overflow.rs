//! A thread that overflows its stack faults through the khal's stack
//! check, `CoreController::STACK_GUARD_SIZE`: a hardware fault raised in
//! the thread, an access to its guard or a stack-limit fault. A khal that
//! checks no stack skips the test.
//!
//! Each frame of the recursion is smaller than a guard, so the frame
//! that crosses the stack's low end writes into the guard and none below
//! it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::hint::black_box;
use scars::Stack;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars_khal::{CoreController, FaultContext, FaultReport};
use scars_test::stack;

type Hal = scars::khal::HAL;

type OverflowF = impl ThreadFn;
static OVERFLOW_STACK: Stack<{ stack::SMALL }> = Stack::new();
static OVERFLOW: Thread<{ Priority::thread(1) }, OverflowF> = Thread::new("overflow");

/// Recurse `depth` calls deep, one small frame per call.
#[inline(never)]
fn descend(depth: u32) -> u32 {
    if depth == 0 {
        return 0;
    }
    black_box(descend(black_box(depth - 1))) + 1
}

/// Whether `report` holds the khal's stack check of the thread whose
/// usable stack starts at `low`: an access to the guard below `low`, or a
/// stack-limit fault.
fn is_stack_check(report: &FaultReport<'_, Hal>, low: usize) -> bool {
    let Some(fault) = report.hardware else {
        return false;
    };
    let guard_size = <Hal as CoreController>::STACK_GUARD_SIZE.unwrap_or(0);
    let in_guard = |address: usize| low - guard_size <= address && address < low;
    // A load or store access fault at a guard address.
    #[cfg(feature = "khal-e310x")]
    let check = matches!(fault.code, 5 | 7) && in_guard(fault.mtval);
    // A MemManage data access violation at a guard address, or one while
    // stacking an exception frame into the guard.
    #[cfg(any(
        feature = "khal-stm32f4",
        feature = "khal-stm32h7",
        feature = "khal-nrf52840"
    ))]
    let check = fault.cfsr & (1 << 4) != 0
        || (fault.cfsr & (1 << 1) != 0
            && fault
                .mmfar
                .is_some_and(|address| in_guard(address as usize)));
    // A UsageFault of `PSPLIM`, STKOF.
    #[cfg(feature = "khal-rp2350")]
    let check = {
        let _ = in_guard;
        fault.cfsr & (1 << 20) != 0
    };
    #[cfg(not(any(
        feature = "khal-e310x",
        feature = "khal-stm32f4",
        feature = "khal-stm32h7",
        feature = "khal-nrf52840",
        feature = "khal-rp2350"
    )))]
    let check = {
        let _ = (fault, in_guard);
        false
    };
    check
}

#[scars::init]
#[define_opaque(OverflowF)]
fn init() {
    if <scars::khal::HAL as CoreController>::STACK_GUARD_SIZE.is_none() {
        scars::println!("the khal checks no stack");
        scars_test::test_succeed();
    }
    set_fault_hook(|report| {
        let FaultContext::Thread(thread) = report.kernel.context() else {
            scars::println!("a fault outside a thread");
            scars_test::test_fail()
        };
        if thread.name != "overflow" {
            scars::println!("a fault outside the overflowing thread");
            scars_test::test_fail();
        }
        if !is_stack_check(report, thread.stack_start) {
            scars::println!("a fault other than the stack check");
            scars_test::test_fail();
        }
        scars_test::test_succeed()
    });

    let _ = OVERFLOW
        .init(OVERFLOW_STACK.init())
        .attach(|| {
            black_box(descend(u32::MAX));
            scars::println!("the recursion returned");
            scars_test::test_fail()
        })
        .start();
}
