#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{Mutex, TryLockError};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const LOW_PRIORITY: Priority = Priority::thread(3);
const HIGH_PRIORITY: Priority = Priority::thread(5);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

type LowThreadF = impl ThreadFn;
type HighThreadF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static LOW_STACK: Stack<STACK_SIZE> = Stack::new();
static LOW_THREAD: Thread<LOW_PRIORITY, LowThreadF> = Thread::new("low");
static HIGH_STACK: Stack<STACK_SIZE> = Stack::new();
static HIGH_THREAD: Thread<HIGH_PRIORITY, HighThreadF> = Thread::new("high");
static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER_THREAD: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

static MUTEX: Mutex<u32> = Mutex::new(0);
static STATE: AtomicU32 = AtomicU32::new(0);

/// `Mutex::try_lock` reports contention instead of blocking.
///
/// HIGH runs as soon as it is spawned, while LOW holds the mutex. Its
/// `try_lock` must return `WouldBlock` and let it run on; blocking there
/// would leave STATE at 0 when LOW resumes.
#[scars::init]
#[define_opaque(LowThreadF, HighThreadF, CheckerF)]
fn init() {
    LOW_THREAD
        .init(LOW_STACK.init())
        .attach(move || {
            let guard = MUTEX.lock();

            HIGH_THREAD
                .init(HIGH_STACK.init())
                .attach(move || {
                    assert!(matches!(MUTEX.try_lock(), Err(TryLockError::WouldBlock)));
                    STATE.store(1, Ordering::SeqCst);

                    loop {
                        scars::delay(Duration::from_secs(60));
                    }
                })
                .start();

            assert_eq!(
                STATE.load(Ordering::SeqCst),
                1,
                "try_lock blocked on the contended mutex"
            );

            drop(guard);

            // Uncontended: HIGH is sleeping and holds nothing.
            let guard = MUTEX.try_lock().expect("uncontended try_lock");
            drop(guard);
            STATE.store(2, Ordering::SeqCst);

            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    CHECKER_THREAD
        .init(CHECKER_STACK.init())
        .attach(move || {
            assert_eq!(STATE.load(Ordering::SeqCst), 2);
            scars_test::test_succeed()
        })
        .start();
}
