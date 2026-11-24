//! Claiming a `ThreadExecutor` from a task on an event-handler executor
//! raises `NotInThread`: the claim binds the executor to the calling
//! thread. Exercises the fault hook: the expected fault ends the test
//! successfully, and returning from the claim fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::task::{EventHandlerExecutor, ThreadExecutor, task_pool::TaskPool};

static EXECUTOR: EventHandlerExecutor<{ Priority::interrupt(1) }> = EventHandlerExecutor::new();
static THREAD_EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type ClaimerF = impl Future<Output = ()>;
static CLAIMERS: TaskPool<ClaimerF, 1> = TaskPool::new();

#[define_opaque(ClaimerF)]
fn claimer() -> ClaimerF {
    async {
        // In an event handler: must raise NotInThread.
        let _ = THREAD_EXECUTOR.init();
        scars_test::test_fail()
    }
}

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::NOT_IN_THREAD));

    let executor = EXECUTOR.init().build();
    let _ = executor.spawn(CLAIMERS.alloc().unwrap().attach(claimer));
}
