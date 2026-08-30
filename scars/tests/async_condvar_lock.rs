//! `LockedCondvar::async_wait` must queue the waiting task on the condvar
//! before releasing the mutex.
//!
//! A task on a thread executor holds a `CeilingMutex` and wakes a notifier
//! thread whose priority equals the mutex ceiling. The ceiling protocol keeps
//! that thread ineligible until the wait releases the mutex, so `notify_one`
//! runs inside the release. A task has no drain gate for a notify delivered
//! before it is queued (`block_current`'s gate is thread-only), so releasing
//! the mutex first loses the wakeup and the task never resumes.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::static_cell::StaticCell;
use scars::sync::{CeilingCondvar, CeilingMutex};
use scars::task::{ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::Duration;
use scars::{EventOptions, Events, WaitEvents};

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const NOTIFIER_PRIORITY: Priority = Priority::thread(5);
const RUNNER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

// Equal to the notifier's priority: the notifier stays ready but
// ineligible while the task holds the mutex, and becomes eligible when
// the wait releases it.
const CEILING: Priority = NOTIFIER_PRIORITY;

const GO_EVENT: Events = 1u32;
const TARGET: u32 = 7;

static LOCK: CeilingMutex<u32, CEILING> = CeilingMutex::new(0);
static CVAR: CeilingCondvar<CEILING> = CeilingCondvar::new();

type WaiterF = impl core::future::Future<Output = ()>;
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
static EXECUTOR: StaticCell<ThreadExecutor> = StaticCell::new();

type NotifierF = impl ThreadFn;
static NOTIFIER_STACK: Stack<STACK_SIZE> = Stack::new();
static NOTIFIER: Thread<NOTIFIER_PRIORITY, NotifierF> = Thread::new("notifier");

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<STACK_SIZE> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[define_opaque(WaiterF)]
fn waiter(notifier: ThreadRef) -> WaiterF {
    async move {
        let guard = LOCK.lock();
        assert_eq!(*guard, 0);

        // The notifier becomes ready here, and runs when the wait
        // releases the mutex.
        notifier.send_events(GO_EVENT);

        let guard = CVAR.async_wait(guard).await;
        let value = *guard;
        drop(guard);

        assert_eq!(value, TARGET);
        scars_test::test_succeed();
    }
}

#[scars::init]
#[define_opaque(NotifierF, RunnerF, WatchdogF)]
fn init() {
    let notifier = NOTIFIER
        .init(NOTIFIER_STACK.init())
        .attach(move || {
            WaitEvents::with_options(GO_EVENT, EventOptions::wait_any()).wait();
            *LOCK.lock() = TARGET;
            CVAR.notify_one();
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(move || {
            let executor = EXECUTOR.init_with(ThreadExecutor::new);
            executor.block_on(
                WAITER_POOL
                    .alloc()
                    .unwrap()
                    .attach(move || waiter(notifier)),
            );
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(2000));
            scars_test::test_fail()
        })
        .start();
}
