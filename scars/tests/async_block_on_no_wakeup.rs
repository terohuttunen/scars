//! `block_on` drives a task whose non-timer arm returns `Pending` without
//! arranging a wakeup, so the task sits in the sleep queue and nowhere else.
//!
//! Only `poll_ready_tasks` may poll a task; a poll anywhere else finishes it
//! without the unlink that follows one, and the slot is then freed with its
//! sleep-queue node still linked. Re-initialising that slot resets the node
//! under the list, which the next `resume_sleeping_tasks` trips on.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};
use scars::Stack;
use scars::prelude::*;
use scars::task::{Sleep, ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use static_cell::StaticCell;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const RUNNER_PRIORITY: Priority = Priority::thread(3);

/// Pending on the first poll, Ready on the second. Queues nothing, so the
/// task is only ever in the sleep queue.
struct ReadyOnSecondPoll(u32);

impl Future for ReadyOnSecondPoll {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        this.0 += 1;
        if this.0 >= 2 {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

type TaskF = impl Future<Output = u32>;
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

static EXECUTOR: StaticCell<ThreadExecutor> = StaticCell::new();

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

#[define_opaque(TaskF)]
fn task(result: u32) -> TaskF {
    async move {
        let _ = scars::select!(
            Sleep::sleep(Duration::from_millis(20)),
            ReadyOnSecondPoll(0)
        )
        .await;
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
            assert_eq!(
                executor.block_on(POOL.alloc().unwrap().attach(|| task(1))),
                1
            );
            let builder = POOL.alloc().expect("slot not reclaimed");
            assert_eq!(executor.block_on(builder.attach(|| task(2))), 2);
            scars_test::test_succeed();
        })
        .start();
}
