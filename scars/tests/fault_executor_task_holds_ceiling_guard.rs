//! A task on an event-handler executor holds a `CeilingMutex` guard at
//! an interrupt ceiling across an `.await` that returns `Pending`. The
//! executor's handler returns with the guard held, which raises
//! `LockHeldAtHandlerReturn`: the expected fault ends the test
//! successfully, and the task's resumption fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::fault::RuntimeError;
use scars::local::LocalExecutor;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingMutex;
use scars::task::{EventHandlerExecutor, Sleep, task_pool::TaskPool};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const CEILING: Priority = Priority::interrupt(2);

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static MUTEX: CeilingMutex<u32, CEILING> = CeilingMutex::new(0);

type HolderF = impl core::future::Future<Output = ()>;
static HOLDER_POOL: TaskPool<HolderF, 1> = TaskPool::new();

type StarterF = impl core::future::Future<Output = ()> + Send;
static STARTER_POOL: TaskPool<StarterF, 1> = TaskPool::new();

#[define_opaque(HolderF)]
fn holder() -> HolderF {
    async {
        let mut guard = MUTEX.lock();
        *guard += 1;
        Sleep::sleep(Duration::from_millis(20)).await;
        drop(guard);
        scars_test::test_fail()
    }
}

/// Spawns `holder`, whose future is not `Send`, from the executor's own
/// context.
#[define_opaque(StarterF)]
fn starter() -> StarterF {
    async {
        let _ = LocalExecutor::spawn(HOLDER_POOL.alloc().unwrap().attach(holder));
    }
}

#[scars::init]
fn init() {
    set_fault_hook(|info| {
        scars_test::expect_fault(info, RuntimeError::LOCK_HELD_AT_HANDLER_RETURN)
    });

    let executor = EXECUTOR.init().build().handle();
    let _ = executor.spawn(STARTER_POOL.alloc().unwrap().attach(starter));
}
