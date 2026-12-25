//! An event handler that overflows the interrupt stack faults through
//! the khal's check of that stack: an access to the guard at the stack's
//! low end, or a stack-limit fault. The fault runs on the top of the
//! interrupt stack, and the fault hook reports it from the event
//! handler's context. A khal that checks no interrupt stack skips the
//! test.
//!
//! Each frame of the recursion is smaller than a guard, so the frame
//! that crosses the stack's low end writes into the guard and none below
//! it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::hint::black_box;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_khal::{FaultContext, FaultReport};
use scars_test::stack;

type Hal = scars::khal::HAL;

const TRIGGER: scars::Events = 1;

type OverflowF = impl EventHandlerFn;
static OVERFLOW: EventHandler<{ Priority::interrupt(1) }, OverflowF> = EventHandler::new();

type SenderF = impl ThreadFn;
static SENDER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static SENDER: Thread<{ Priority::thread(1) }, SenderF> = Thread::new("sender");

/// Whether the khal checks its interrupt stack.
const CHECKED: bool = cfg!(any(
    feature = "khal-e310x",
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840",
    feature = "khal-rp2350"
));

/// Recurse `depth` calls deep, one small frame per call.
#[inline(never)]
fn descend(depth: u32) -> u32 {
    if depth == 0 {
        return 0;
    }
    black_box(descend(black_box(depth - 1))) + 1
}

/// Whether `report` holds the khal's check of the interrupt stack: an
/// access to the guard at the stack's low end, or a stack-limit fault.
fn is_stack_check(report: &FaultReport<'_, Hal>) -> bool {
    let Some(fault) = report.hardware else {
        return false;
    };
    // A load or store access fault in the ISR stack's 32-byte PMP guard,
    // from `_isr_stack_start` up.
    #[cfg(feature = "khal-e310x")]
    let check = {
        unsafe extern "C" {
            static _isr_stack_start: u8;
        }
        let low = &raw const _isr_stack_start as usize;
        matches!(fault.code, 5 | 7) && (low..low + 32).contains(&fault.mtval)
    };
    // A MemManage fault while stacking an exception frame into the main
    // stack's 256-byte MPU guard, from `_stack_end` up, or a data access
    // violation at a guard address.
    #[cfg(any(
        feature = "khal-stm32f4",
        feature = "khal-stm32h7",
        feature = "khal-nrf52840"
    ))]
    let check = {
        unsafe extern "C" {
            static _stack_end: u8;
        }
        let low = &raw const _stack_end as usize;
        fault.cfsr & (1 << 4) != 0
            || (fault.cfsr & (1 << 1) != 0
                && fault
                    .mmfar
                    .is_some_and(|address| (low..low + 256).contains(&(address as usize))))
    };
    // A UsageFault of `MSPLIM`, STKOF.
    #[cfg(feature = "khal-rp2350")]
    let check = fault.cfsr & (1 << 20) != 0;
    #[cfg(not(any(
        feature = "khal-e310x",
        feature = "khal-stm32f4",
        feature = "khal-stm32h7",
        feature = "khal-nrf52840",
        feature = "khal-rp2350"
    )))]
    let check = {
        let _ = fault;
        false
    };
    check
}

#[scars::init]
#[define_opaque(OverflowF, SenderF)]
fn init() {
    if !CHECKED {
        scars::println!("the khal checks no interrupt stack");
        scars_test::test_succeed();
    }
    set_fault_hook(|report| {
        let FaultContext::EventHandler { .. } = report.kernel.context() else {
            scars::println!("a fault outside an event handler");
            scars_test::test_fail()
        };
        if !is_stack_check(report) {
            scars::println!("a fault other than the interrupt stack check");
            scars_test::test_fail();
        }
        scars_test::test_succeed()
    });

    let sender = OVERFLOW
        .init()
        .attach(|| {
            black_box(descend(u32::MAX));
            scars::println!("the recursion returned");
            scars_test::test_fail()
        })
        .sender();

    let _ = SENDER
        .init(SENDER_STACK.init())
        .attach(move || {
            sender.send_events(TRIGGER);
            scars::delay(Duration::from_millis(1000));
            scars::println!("the event handler did not fault");
            scars_test::test_fail()
        })
        .start();
}
