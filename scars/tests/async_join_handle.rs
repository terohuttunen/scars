//! Awaiting a `JoinHandle` yields the task's output. The joiner is woken
//! through the task waker alone (`Task::poll` -> `on_result_waker.wake()`),
//! so this covers the waker actually queueing the task for polling rather
//! than only rousing the executor.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::task::{EventHandlerExecutor, JoinHandle, Sleep, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const WATCHDOG_PRIORITY: Priority = Priority::thread(3);
const WAKE: scars::events::Events = 1 << 0;

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();

type WorkerF = impl core::future::Future<Output = u32>;
type JoinerF = impl core::future::Future<Output = ()>;
static WORKER_POOL: TaskPool<WorkerF, 1> = TaskPool::new();
static JOINER_POOL: TaskPool<JoinerF, 1> = TaskPool::new();

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<STACK_SIZE> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[define_opaque(WorkerF)]
fn worker() -> WorkerF {
    async {
        // Park first, so the joiner has registered its waker before the
        // worker completes.
        Sleep::sleep(Duration::from_millis(5)).await;
        42u32
    }
}

#[define_opaque(JoinerF)]
fn joiner(worker_handle: JoinHandle<u32>) -> JoinerF {
    async move {
        assert_eq!(worker_handle.await, 42);
        scars_test::test_succeed();
    }
}

#[scars::init]
#[define_opaque(WatchdogF)]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    let worker_handle = executor.spawn(WORKER_POOL.alloc().unwrap().attach(worker));
    let _ = executor.spawn(
        JOINER_POOL
            .alloc()
            .unwrap()
            .attach(move || joiner(worker_handle)),
    );

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(500));
            scars_test::test_fail()
        })
        .start();

    executor.send_events(WAKE);
}
