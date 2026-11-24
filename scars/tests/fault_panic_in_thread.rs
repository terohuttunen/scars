//! A panic in a thread, a division by zero, reaches the fault hook as a
//! `Panic` in that thread's context, with the location of the division
//! and the core's interrupts masked.
//!
//! - The waker, at the higher priority, delays 10 ms and sets `WOKE`.
//! - The divider divides by zero while the waker is blocked.
//! - The fault hook checks the code, the location's file and that it runs
//!   outside an interrupt handler, then spins 40 ms, past the waker's
//!   deadline, and checks that the waker has not run.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::hint::black_box;
use scars::Stack;
use scars::fault::Panic;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

/// Set by the waker when its delay ends.
static WOKE: AtomicBool = AtomicBool::new(false);

type WakerF = impl ThreadFn;
static WAKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WAKER: Thread<{ Priority::thread(2) }, WakerF> = Thread::new("waker");

type DividerF = impl ThreadFn;
static DIVIDER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static DIVIDER: Thread<{ Priority::thread(1) }, DividerF> = Thread::new("divider");

#[scars::init]
#[define_opaque(WakerF, DividerF)]
fn init() {
    set_fault_hook(|info| {
        if info.error.code() != Panic::CODE {
            scars_test::expect_fault(info, Panic::CODE)
        }
        if info.location.map(|location| location.file()) != Some(file!()) {
            scars_test::test_fail()
        }
        if scars::in_interrupt() {
            scars_test::test_fail()
        }
        let entry = Instant::now();
        while Instant::now() < entry + Duration::from_millis(40) {}
        if WOKE.load(Ordering::SeqCst) {
            scars_test::test_fail()
        }
        scars_test::test_succeed()
    });

    WAKER
        .init(WAKER_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(10));
            WOKE.store(true, Ordering::SeqCst);
            scars::delay(Duration::MAX);
            scars_test::test_fail()
        })
        .start();

    DIVIDER
        .init(DIVIDER_STACK.init())
        .attach(|| {
            black_box(1u32 / black_box(0u32));
            scars_test::test_fail()
        })
        .start();
}
