//! `LocalExecutor::block_on` from a task on an event-handler executor
//! raises `NotInThread`: only a thread blocks until a task completes.
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and returning from `block_on` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::fault::RuntimeError;
use scars::local::LocalExecutor;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::task::{EventHandlerExecutor, task_pool::TaskPool};

static EXECUTOR: EventHandlerExecutor<{ Priority::interrupt(1) }> = EventHandlerExecutor::new();

type OuterF = impl Future<Output = ()>;
static OUTER: TaskPool<OuterF, 1> = TaskPool::new();

type InnerF = impl Future<Output = ()>;
static INNER: TaskPool<InnerF, 1> = TaskPool::new();

#[define_opaque(InnerF)]
fn inner() -> InnerF {
    async {}
}

#[define_opaque(OuterF)]
fn outer() -> OuterF {
    async {
        // In an event handler: must raise NotInThread.
        LocalExecutor::block_on(INNER.alloc().unwrap().attach(inner));
        scars_test::test_fail()
    }
}

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::NOT_IN_THREAD));

    let executor = EXECUTOR.init().build();
    let _ = executor.spawn(OUTER.alloc().unwrap().attach(outer));
}
