//! A `Condvar::async_wait` cancelled while another thread holds the
//! mutex. The wait released the mutex before parking; the cancel drops
//! a guard that holds nothing while a holder thread owns the lock. The
//! drop releases nothing, and the task locks the mutex again once the
//! holder lets go.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::{Condvar, Mutex};
use scars::task::{ThreadExecutor, task_pool::TaskPool, timeout};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const RUNNER_PRIORITY: Priority = Priority::thread(3);
const HOLDER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

static LOCK: Mutex<u32> = Mutex::new(0);
static CVAR: Condvar = Condvar::new();

type WaiterF = impl core::future::Future<Output = ()>;
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type HolderF = impl ThreadFn;
static HOLDER_STACK: Stack<STACK_SIZE> = Stack::new();
static HOLDER: Thread<HOLDER_PRIORITY, HolderF> = Thread::new("holder");

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<STACK_SIZE> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[define_opaque(WaiterF)]
fn waiter() -> WaiterF {
    async move {
        let guard = LOCK.lock();
        // The wait releases the mutex; the holder takes it while the
        // task is parked and keeps it past the deadline.
        let cancelled = timeout(Duration::from_millis(10), CVAR.async_wait(guard)).await;
        assert!(cancelled.is_err());

        let guard = LOCK.lock();
        assert_eq!(*guard, 1);
        drop(guard);
        scars_test::test_succeed();
    }
}

#[scars::init]
#[define_opaque(HolderF, RunnerF, WatchdogF)]
fn init() {
    RUNNER
        .init(RUNNER_STACK.init())
        .attach(move || {
            let executor = EXECUTOR.init().build();
            executor.block_on(WAITER_POOL.alloc().unwrap().attach(waiter));
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    HOLDER
        .init(HOLDER_STACK.init())
        .attach(move || {
            let mut guard = LOCK.lock();
            *guard = 1;
            scars::delay(Duration::from_millis(100));
            drop(guard);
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
