//! A pool slot is reusable after `block_on` reclaims it, even when the task
//! finished outside `poll_ready_tasks`.
//!
//! `select!(Sleep, yield_now())` parks the task in the sleep queue on its
//! first poll and re-queues it on the pending-ready queue, so the poll that
//! completes it finds the task linked in both. Reclaiming the slot must
//! unlink it from each, or re-initializing it resets nodes the lists still
//! point at.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::sync::atomic::{AtomicU32, Ordering};
use scars::Stack;
use scars::prelude::*;
use scars::task::{Sleep, ThreadExecutor, task_pool::TaskPool, yield_now};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use static_cell::StaticCell;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const RUNNER_PRIORITY: Priority = Priority::thread(3);

static POLLED: AtomicU32 = AtomicU32::new(0);

type TaskF = impl core::future::Future<Output = u32>;
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

static EXECUTOR: StaticCell<ThreadExecutor> = StaticCell::new();

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

#[define_opaque(TaskF)]
fn task(sleep_ms: u64, result: u32) -> TaskF {
    async move {
        POLLED.fetch_add(1, Ordering::SeqCst);
        let _ = scars::select!(Sleep::sleep(Duration::from_millis(sleep_ms)), yield_now()).await;
        result
    }
}

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init_with(ThreadExecutor::new);

            // The sleep outlives the task, so the task is still sleep-queued
            // when the yield arm completes it.
            assert_eq!(
                executor.block_on(POOL.alloc().unwrap().attach(|| task(500, 1))),
                1
            );

            let builder = POOL.alloc().expect("pool slot was not reclaimed");
            assert_eq!(executor.block_on(builder.attach(|| task(500, 2))), 2);

            assert_eq!(POLLED.load(Ordering::SeqCst), 2);
            scars_test::test_succeed();
        })
        .start();
}
