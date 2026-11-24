//! A runtime error raised from a thread with interrupts enabled reaches
//! the fault hook in that thread's context, with the location that
//! raised it and the core's interrupts masked.
//!
//! - The waker, at the higher priority, delays 10 ms and sets `WOKE`.
//! - The raiser raises `TimeOverflow` while the waker is blocked.
//! - The fault hook checks the location's file and that it runs outside
//!   an interrupt handler, then spins 40 ms, past the waker's deadline,
//!   and checks that the waker has not run.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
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

type RaiserF = impl ThreadFn;
static RAISER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RAISER: Thread<{ Priority::thread(1) }, RaiserF> = Thread::new("raiser");

#[scars::init]
#[define_opaque(WakerF, RaiserF)]
fn init() {
    set_fault_hook(|info| {
        if info.error.code() != RuntimeError::TIME_OVERFLOW {
            scars_test::expect_fault(info, RuntimeError::TIME_OVERFLOW)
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

    RAISER
        .init(RAISER_STACK.init())
        .attach(|| {
            scars::runtime_error!(RuntimeError::TimeOverflow);
        })
        .start();
}
