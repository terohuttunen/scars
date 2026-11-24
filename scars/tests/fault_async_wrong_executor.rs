//! An `AsyncMutex` binds to the executor of its first acquisition; a
//! `lock` from a task on another executor raises `WrongExecutor`.
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and returning from `lock` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::AsyncMutex;
use scars::task::{EventHandlerExecutor, ExecutorHandle, task_pool::TaskPool};

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);

static BINDER_EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static INTRUDER_EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static MUTEX: AsyncMutex<u32> = AsyncMutex::new(0);

type BinderF = impl Future<Output = ()>;
type IntruderF = impl Future<Output = ()>;
static BINDER_POOL: TaskPool<BinderF, 1> = TaskPool::new();
static INTRUDER_POOL: TaskPool<IntruderF, 1> = TaskPool::new();

#[define_opaque(BinderF)]
fn binder(intruder_executor: ExecutorHandle) -> BinderF {
    async move {
        // Binds the mutex to this executor; the binding outlives the guard.
        drop(MUTEX.lock().await);
        let _ = intruder_executor.spawn(INTRUDER_POOL.alloc().unwrap().attach(intruder));
    }
}

#[define_opaque(IntruderF)]
fn intruder() -> IntruderF {
    async {
        // Bound to the binder's executor: must raise WrongExecutor.
        let _guard = MUTEX.lock().await;
        scars_test::test_fail()
    }
}

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::WRONG_EXECUTOR));

    let binder_executor = BINDER_EXECUTOR.init().build();
    let intruder_executor = INTRUDER_EXECUTOR.init().build().handle();
    let _ = binder_executor.spawn(
        BINDER_POOL
            .alloc()
            .unwrap()
            .attach(|| binder(intruder_executor)),
    );
}
