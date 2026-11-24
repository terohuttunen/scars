//! `WaitForEvents` polled by a task on a thread executor, which has no
//! event source, raises `WrongExecutor`. Exercises the fault hook: the
//! expected fault ends the test successfully, and returning from the
//! await fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::task::{ThreadExecutor, WaitForEvents, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<{ Priority::thread(1) }, RunnerF> = Thread::new("runner");

static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type WaiterF = impl Future<Output = ()>;
static WAITERS: TaskPool<WaiterF, 1> = TaskPool::new();

#[define_opaque(WaiterF)]
fn waiter() -> WaiterF {
    async {
        // A thread executor has no event source: must raise WrongExecutor.
        let _ = WaitForEvents::any(1).await;
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::WRONG_EXECUTOR));

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init().build();
            executor.block_on(WAITERS.alloc().unwrap().attach(waiter));
            scars_test::test_fail()
        })
        .start();
}
