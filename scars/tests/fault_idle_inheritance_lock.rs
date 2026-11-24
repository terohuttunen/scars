//! An inheritance lock taken by the idle thread raises
//! `IdleThreadInheritanceLock`. Exercises the fault hook: the fault ends
//! the test successfully, and the checker fails it when none occurs.
//!
//! - The idle hook locks the mutex once, holding it until 20 ms.
//! - `contender` (3) locks the mutex at 10 ms.
//! - The checker (5) fails the test at 100 ms.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::Mutex;
use scars::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

static MUTEX: Mutex<u32> = Mutex::new(0);

/// The test's start, in ticks; written by `init` before the idle hook
/// first runs.
static START: AtomicU64 = AtomicU64::new(0);
/// Set by the idle hook's one pass that takes the mutex.
static IDLE_LOCKED: AtomicBool = AtomicBool::new(false);

#[scars::idle_thread_hook]
fn idle() {
    if IDLE_LOCKED.swap(true, Ordering::SeqCst) {
        return;
    }
    let start = Instant::from_ticks(START.load(Ordering::SeqCst));
    // Must raise IdleThreadInheritanceLock.
    let guard = MUTEX.lock();
    // `contender` locks the mutex meanwhile.
    while Instant::now() < start + Duration::from_millis(20) {}
    drop(guard);
}

type ContenderF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static CONTENDER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CONTENDER: Thread<{ Priority::thread(3) }, ContenderF> = Thread::new("contender");
static CHECKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static CHECKER: Thread<{ Priority::thread(5) }, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(ContenderF, CheckerF)]
fn init() {
    set_fault_hook(|info| {
        scars_test::expect_fault(info, RuntimeError::IDLE_THREAD_INHERITANCE_LOCK)
    });
    let start = Instant::now();
    START.store(start.as_ticks(), Ordering::SeqCst);

    CONTENDER
        .init(CONTENDER_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(10));
            drop(MUTEX.lock());
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(100));
            scars::println!("no fault from the inheritance lock taken by the idle thread");
            scars_test::test_fail()
        })
        .start();
}
