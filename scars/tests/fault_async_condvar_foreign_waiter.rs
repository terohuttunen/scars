//! A task on one executor waits on an `AsyncCondvar` with the guard of
//! an `AsyncMutex` bound to another: must raise `WrongExecutor`.
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and the binder's deadline fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::{AsyncCondvar, AsyncMutex};
use scars::task::{EventHandlerExecutor, ExecutorHandle, Sleep, task_pool::TaskPool};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);

static BINDER_EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static WAITER_EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static MUTEX: AsyncMutex<u32> = AsyncMutex::new(0);
static CONDVAR: AsyncCondvar = AsyncCondvar::new();

type BinderF = impl Future<Output = ()>;
type WaiterF = impl Future<Output = ()>;
static BINDER_POOL: TaskPool<BinderF, 1> = TaskPool::new();
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();

#[define_opaque(BinderF)]
fn binder(waiter_executor: ExecutorHandle) -> BinderF {
    async move {
        // Binds the mutex to this executor; the guard moves to the waiter.
        let guard = MUTEX.lock().await;
        let _ = waiter_executor.spawn(WAITER_POOL.alloc().unwrap().attach(|| waiter(guard)));
        Sleep::sleep(Duration::from_millis(10)).await;
        CONDVAR.notify_one();
        Sleep::sleep(Duration::from_millis(100)).await;
        scars::println!("the wait on the other executor raised no fault");
        scars_test::test_fail()
    }
}

#[define_opaque(WaiterF)]
fn waiter(guard: scars::sync::AsyncMutexGuard<'static, u32>) -> WaiterF {
    async move {
        // On an executor other than the guard's: must raise WrongExecutor.
        let _guard = CONDVAR.wait(guard).await;
        scars_test::test_fail()
    }
}

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::WRONG_EXECUTOR));

    let binder_executor = BINDER_EXECUTOR.init().build();
    let waiter_executor = WAITER_EXECUTOR.init().build().handle();
    let _ = binder_executor.spawn(
        BINDER_POOL
            .alloc()
            .unwrap()
            .attach(|| binder(waiter_executor)),
    );
}
