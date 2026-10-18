//! A thread waits on a condvar with the guard of a mutex whose waiter
//! has boosted it; the wait releases the mutex, which drops the boost.
//! The condvar orders the waiter at its priority once blocked: a
//! `notify_one` wakes a higher-priority waiter queued after it first.
//!
//! - `low` (1) locks the mutex and sleeps; `boost` (5) blocks on the
//!   mutex meanwhile, raising `low` to 5.
//! - `low` waits on the condvar, which releases the mutex to `boost`.
//! - `mid` (3) waits on the condvar.
//! - The checker (6) notifies one waiter: `mid`.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{Condvar, Mutex};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const LOW: u32 = 1;
const MID: u32 = 3;

static MUTEX: Mutex<u32> = Mutex::new(0);
static CONDVAR: Condvar = Condvar::new();

/// The base priority of the first waiter the condvar woke; 0 for none.
static FIRST_WOKEN: AtomicU32 = AtomicU32::new(0);

type LowF = impl ThreadFn;
type BoostF = impl ThreadFn;
type MidF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static LOW_STACK: Stack<{ stack::SMALL }> = Stack::new();
static LOW_THREAD: Thread<{ Priority::thread(1) }, LowF> = Thread::new("low");
static BOOST_STACK: Stack<{ stack::SMALL }> = Stack::new();
static BOOST_THREAD: Thread<{ Priority::thread(5) }, BoostF> = Thread::new("boost");
static MID_STACK: Stack<{ stack::SMALL }> = Stack::new();
static MID_THREAD: Thread<{ Priority::thread(3) }, MidF> = Thread::new("mid");
static CHECKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static CHECKER: Thread<{ Priority::thread(6) }, CheckerF> = Thread::new("checker");

/// Wait on the condvar under the mutex, then record `priority` as the
/// first woken if none is.
fn wait_and_record(
    guard: scars::sync::MutexGuard<u32, scars::sync::InheritanceLock>,
    priority: u32,
) -> ! {
    let guard = CONDVAR.wait(guard);
    let _ = FIRST_WOKEN.compare_exchange(0, priority, Ordering::SeqCst, Ordering::SeqCst);
    drop(guard);
    loop {
        scars::delay(Duration::from_secs(1));
    }
}

#[scars::init]
#[define_opaque(LowF, BoostF, MidF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());
    let start = Instant::now();

    LOW_THREAD
        .init(LOW_STACK.init())
        .attach(move || {
            let guard = MUTEX.lock();
            // `boost` blocks on the mutex meanwhile.
            scars::delay_until(start + Duration::from_millis(20));
            wait_and_record(guard, LOW)
        })
        .start();

    BOOST_THREAD
        .init(BOOST_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(10));
            drop(MUTEX.lock());
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();

    MID_THREAD
        .init(MID_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(30));
            wait_and_record(MUTEX.lock(), MID)
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(40));
            CONDVAR.notify_one();
            scars::delay(Duration::from_millis(10));
            let first = FIRST_WOKEN.load(Ordering::SeqCst);
            if first != MID {
                scars::printkln!("notify_one woke the waiter of priority {}", first);
                scars_test::test_fail()
            }
            scars_test::test_succeed()
        })
        .start();
}
