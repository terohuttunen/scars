//! `JoinHandle::join` blocks the calling thread until a task running on
//! another executor finishes, and yields its output.
//!
//! The executor runs as an event handler at interrupt priority; the joining
//! thread only waits, woken by the waker that `finish` fires.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::task::{EventHandlerExecutor, Sleep, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const JOINER_PRIORITY: Priority = Priority::thread(3);
const WATCHDOG_PRIORITY: Priority = Priority::thread(4);

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();

type WorkerF = impl core::future::Future<Output = u32>;
static WORKER_POOL: TaskPool<WorkerF, 1> = TaskPool::new();

type JoinerF = impl ThreadFn;
static JOINER_STACK: Stack<STACK_SIZE> = Stack::new();
static JOINER: Thread<JOINER_PRIORITY, JoinerF> = Thread::new("joiner");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<STACK_SIZE> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[define_opaque(WorkerF)]
fn worker() -> WorkerF {
    async {
        // Park first, so the joiner is already waiting when `finish` runs.
        Sleep::sleep(Duration::from_millis(10)).await;
        42u32
    }
}

#[scars::init]
#[define_opaque(JoinerF, WatchdogF)]
fn init() {
    let handle = EXECUTOR.init().publish().build().handle();

    JOINER
        .init(JOINER_STACK.init())
        .attach(move || {
            let join = handle.spawn(WORKER_POOL.alloc().unwrap().attach(worker));
            assert_eq!(join.join(), 42);
            // The join read the value and marked the empty slot DRAINED; the
            // executor reaps it on its next poll cycle, so wait for the slot
            // to become available again.
            let mut freed = false;
            for _ in 0..100 {
                if WORKER_POOL.alloc().is_some() {
                    freed = true;
                    break;
                }
                scars::delay(Duration::from_millis(1));
            }
            assert!(freed, "joined slot was not freed");
            scars_test::test_succeed();
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(500));
            scars_test::test_fail()
        })
        .start();
}
