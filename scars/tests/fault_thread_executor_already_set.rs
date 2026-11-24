//! A thread that claims a second `ThreadExecutor` raises
//! `ThreadExecutorAlreadySet`: a thread polls one executor. Exercises the
//! fault hook: the expected fault ends the test successfully, and
//! returning from the second claim fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::task::ThreadExecutor;
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<{ Priority::thread(1) }, RunnerF> = Thread::new("runner");

static FIRST: ThreadExecutor = ThreadExecutor::new();
static SECOND: ThreadExecutor = ThreadExecutor::new();

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let _first = FIRST.init().build();

            set_fault_hook(|info| {
                scars_test::expect_fault(info, RuntimeError::THREAD_EXECUTOR_ALREADY_SET)
            });
            // The thread polls FIRST: must raise ThreadExecutorAlreadySet.
            let _second = SECOND.init();
            scars_test::test_fail()
        })
        .start();
}
