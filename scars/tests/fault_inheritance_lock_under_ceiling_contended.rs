//! A thread holding a scoped ceiling lock that locks a contended
//! inheritance lock raises `InheritanceLockUnderCeiling`, as an
//! uncontended lock does. Exercises the fault hook: the fault ends the
//! test successfully, and the checker fails it when none occurs.
//!
//! - `owner` (1) locks the mutex and sleeps.
//! - `waiter` (2) takes the ceiling lock (thread 3) and locks the mutex.
//! - The checker (5) fails the test once the fault is overdue.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::pin::Pin;
use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::{CeilingLock, Mutex};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const CEILING: Priority = Priority::thread(3);

static CEILING_LOCK: CeilingLock<CEILING> = CeilingLock::new();
static MUTEX: Mutex<u32> = Mutex::new(0);

type OwnerF = impl ThreadFn;
type WaiterF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static OWNER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static OWNER: Thread<{ Priority::thread(1) }, OwnerF> = Thread::new("owner");
static WAITER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WAITER: Thread<{ Priority::thread(2) }, WaiterF> = Thread::new("waiter");
static CHECKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static CHECKER: Thread<{ Priority::thread(5) }, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(OwnerF, WaiterF, CheckerF)]
fn init() {
    set_fault_hook(|info| {
        scars_test::expect_fault(info, RuntimeError::INHERITANCE_LOCK_UNDER_CEILING)
    });
    let start = Instant::now();

    OWNER
        .init(OWNER_STACK.init())
        .attach(move || {
            let guard = MUTEX.lock();
            // `waiter` locks the mutex meanwhile.
            scars::delay_until(start + Duration::from_millis(20));
            drop(guard);
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();

    WAITER
        .init(WAITER_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(10));
            let _ceiling = Pin::static_ref(&CEILING_LOCK).lock();
            // Must raise InheritanceLockUnderCeiling.
            let _guard = MUTEX.lock();
            scars_test::test_fail()
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(100));
            scars::println!("no fault from the inheritance lock taken under a ceiling lock");
            scars_test::test_fail()
        })
        .start();
}
