//! A critical section on one core and a spin lock on the other take the
//! one global lock: a counter incremented under the critical section on
//! core 0 and under the spin lock on core 1 loses no increment.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::cell::UnsafeCell;
use scars::CoreId;
use scars::Stack;
use scars::prelude::*;
use scars::sync::SpinLock;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::critical_section;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const PRIORITY: Priority = Priority::thread(2);
const ROUNDS: u32 = 100_000;

/// Incremented under the critical section on core 0 and under `SPIN` on
/// core 1, with a plain read-modify-write.
struct Counter(UnsafeCell<u32>);

// SAFETY: every access is under the global lock, which the critical
// section and `SPIN` both take.
unsafe impl Sync for Counter {}

static COUNTER: Counter = Counter(UnsafeCell::new(0));
static SPIN: SpinLock = SpinLock::new();
static DONE: AtomicU32 = AtomicU32::new(0);

type SectionF = impl ThreadFn;
type SpinF = impl ThreadFn;

static STACK0: Stack<{ stack::MEDIUM }> = Stack::new();
static SECTION: Thread<PRIORITY, SectionF, { CoreId::DEFAULT }> = Thread::new("section");
static STACK1: Stack<{ stack::MEDIUM }> = Stack::new();
static SPINNER: Thread<PRIORITY, SpinF, { CoreId::new(1) }> = Thread::new("spinner");

/// Increment `COUNTER` without an atomic read-modify-write.
///
/// # Safety
/// The caller holds the global lock.
unsafe fn increment() {
    // SAFETY: the caller's lock excludes every other access.
    unsafe {
        let value = core::ptr::read_volatile(COUNTER.0.get());
        core::ptr::write_volatile(COUNTER.0.get(), value + 1);
    }
}

#[scars::init]
#[define_opaque(SectionF, SpinF)]
fn init() {
    SPINNER
        .init(STACK1.init())
        .attach(|| {
            for _ in 0..ROUNDS {
                let _guard = SPIN.lock();
                // SAFETY: `SPIN` holds the global lock.
                unsafe { increment() };
            }
            DONE.fetch_add(1, Ordering::SeqCst);
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();

    SECTION
        .init(STACK0.init())
        .attach(|| {
            for _ in 0..ROUNDS {
                // SAFETY: the critical section holds the global lock.
                critical_section::with(|_| unsafe { increment() });
            }
            DONE.fetch_add(1, Ordering::SeqCst);
            while DONE.load(Ordering::SeqCst) < 2 {
                scars::delay(Duration::from_millis(1));
            }
            let total = critical_section::with(|_| unsafe { *COUNTER.0.get() });
            assert_eq!(total, 2 * ROUNDS);
            scars_test::test_succeed()
        })
        .start();
}
