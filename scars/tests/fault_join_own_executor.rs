//! `join` on an unfinished task of the thread executor the calling thread
//! drives raises `JoinOwnExecutor`: the task can only advance inside this
//! thread's `block_on`, which the wait would never reach. Exercises the
//! fault hook: the expected fault ends the test successfully, and returning
//! from `join` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::task::{Sleep, ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const RUNNER_PRIORITY: Priority = Priority::thread(3);

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type TaskF = impl Future<Output = u32>;
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

#[define_opaque(TaskF)]
fn task() -> TaskF {
    async {
        Sleep::sleep(Duration::from_secs(60)).await;
        1
    }
}

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::JOIN_OWN_EXECUTOR));

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init().build();
            let join = executor.spawn(POOL.alloc().unwrap().attach(task));
            // Nothing but this thread's `block_on` polls the task: must
            // raise JoinOwnExecutor.
            let _ = join.join();
            scars_test::test_fail()
        })
        .start();
}
