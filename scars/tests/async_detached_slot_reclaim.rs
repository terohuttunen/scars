//! A detached task's pool slot is reclaimed once the task finishes, even
//! though its `JoinHandle` was dropped while the task was still running.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::task::{EventHandlerExecutor, LocalExecutor, Sleep, task_pool::TaskPool};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const WAKE: scars::events::Events = 1 << 0;

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static RUNS: AtomicU32 = AtomicU32::new(0);

type WorkerF = impl core::future::Future<Output = ()>;
type CtlF = impl core::future::Future<Output = ()>;
static WORKER_POOL: TaskPool<WorkerF, 1> = TaskPool::new();
static CTL_POOL: TaskPool<CtlF, 1> = TaskPool::new();

#[define_opaque(WorkerF)]
fn worker() -> WorkerF {
    async {
        // Still running when the spawner drops the handle.
        Sleep::sleep(Duration::from_millis(2)).await;
        RUNS.fetch_add(1, Ordering::SeqCst);
    }
}

#[define_opaque(CtlF)]
fn ctl() -> CtlF {
    async {
        Sleep::sleep(Duration::from_millis(10)).await;
        assert_eq!(RUNS.load(Ordering::SeqCst), 1, "detached task did not run");

        // The slot must be free again, and usable for another detached task.
        let builder = WORKER_POOL.alloc().expect("detached slot was not freed");
        let _ = LocalExecutor::spawn(builder.attach(worker));

        Sleep::sleep(Duration::from_millis(10)).await;
        assert_eq!(RUNS.load(Ordering::SeqCst), 2, "reused slot did not run");
        assert!(WORKER_POOL.alloc().is_some(), "reused slot was not freed");
        scars_test::test_succeed();
    }
}

#[scars::init]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    // Detached: the handle is dropped before the task has been polled.
    let _ = executor.spawn(WORKER_POOL.alloc().unwrap().attach(worker));
    let _ = executor.spawn(CTL_POOL.alloc().unwrap().attach(ctl));
    executor.send_events(WAKE);
}
