//! A `JoinHandle` polled after its output was taken raises
//! `PolledAfterCompletion`. A task awaits the handle of a finished task
//! twice; the fault hook is installed between the awaits. The expected
//! fault ends the test successfully, and returning from the second await
//! fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::task::{JoinHandle, ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<{ Priority::thread(1) }, RunnerF> = Thread::new("runner");

static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type ValueF = impl Future<Output = u32>;
static VALUES: TaskPool<ValueF, 1> = TaskPool::new();

type AwaiterF = impl Future<Output = ()>;
static AWAITERS: TaskPool<AwaiterF, 1> = TaskPool::new();

#[define_opaque(ValueF)]
fn value() -> ValueF {
    async { 1 }
}

#[define_opaque(AwaiterF)]
fn awaiter(mut join: JoinHandle<u32>) -> AwaiterF {
    async move {
        if (&mut join).await != 1 {
            scars_test::test_fail()
        }

        set_fault_hook(|info| {
            scars_test::expect_fault(info, RuntimeError::POLLED_AFTER_COMPLETION)
        });
        // The output is taken: must raise PolledAfterCompletion.
        let _ = (&mut join).await;
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init().build();
            let join = executor.spawn(VALUES.alloc().unwrap().attach(value));
            executor.block_on(AWAITERS.alloc().unwrap().attach(|| awaiter(join)));
            scars_test::test_fail()
        })
        .start();
}
