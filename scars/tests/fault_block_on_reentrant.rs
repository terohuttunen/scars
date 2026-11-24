//! `block_on` from inside a task the same executor is polling raises
//! `ExecutorReentered`: the nested poll could reach the outer task again
//! while its poll is still on the stack. Exercises the fault hook: the
//! expected fault ends the test successfully, and returning from the
//! nested `block_on` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::task::{LocalExecutor, ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const RUNNER_PRIORITY: Priority = Priority::thread(3);

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type InnerF = impl Future<Output = u32>;
static INNER_POOL: TaskPool<InnerF, 1> = TaskPool::new();

type OuterF = impl Future<Output = u32>;
static OUTER_POOL: TaskPool<OuterF, 1> = TaskPool::new();

#[define_opaque(InnerF)]
fn inner() -> InnerF {
    async { 1 }
}

#[define_opaque(OuterF)]
fn outer() -> OuterF {
    async move {
        // Polled by the executor `LocalExecutor` resolves: must raise
        // ExecutorReentered.
        let _ = LocalExecutor::block_on(INNER_POOL.alloc().unwrap().attach(inner));
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::EXECUTOR_REENTERED));

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init().build();
            let _ = executor.block_on(OUTER_POOL.alloc().unwrap().attach(outer));
            scars_test::test_fail()
        })
        .start();
}
