//! Threads wait on a condvar with the guard of a ceiling mutex; the
//! wait releases the mutex, which drops each to its base priority. A
//! `notify_one` wakes the higher-priority waiter first.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{CeilingLock, CeilingMutex, Condvar, MutexGuard};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const CEILING: Priority = Priority::thread(5);
const LOW: u32 = 1;
const MID: u32 = 3;

static MUTEX: CeilingMutex<u32, CEILING> = CeilingMutex::new(0);
static CONDVAR: Condvar = Condvar::new();
static FIRST_WOKEN: AtomicU32 = AtomicU32::new(0);

type LowF = impl ThreadFn;
type MidF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static LOW_STACK: Stack<{ stack::SMALL }> = Stack::new();
static LOW_THREAD: Thread<{ Priority::thread(1) }, LowF> = Thread::new("low");
static MID_STACK: Stack<{ stack::SMALL }> = Stack::new();
static MID_THREAD: Thread<{ Priority::thread(3) }, MidF> = Thread::new("mid");
static CHECKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static CHECKER: Thread<{ Priority::thread(6) }, CheckerF> = Thread::new("checker");

fn wait_and_record(guard: MutexGuard<u32, CeilingLock<CEILING>>, priority: u32) -> ! {
    let guard = CONDVAR.wait(guard);
    let _ = FIRST_WOKEN.compare_exchange(0, priority, Ordering::SeqCst, Ordering::SeqCst);
    drop(guard);
    loop {
        scars::delay(Duration::from_secs(1));
    }
}

#[scars::init]
#[define_opaque(LowF, MidF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());
    let start = Instant::now();

    LOW_THREAD
        .init(LOW_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(10));
            wait_and_record(MUTEX.lock(), LOW)
        })
        .start();

    MID_THREAD
        .init(MID_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(20));
            wait_and_record(MUTEX.lock(), MID)
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            scars::delay_until(start + Duration::from_millis(30));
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
