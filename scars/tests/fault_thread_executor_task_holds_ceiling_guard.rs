//! A spawned task on a thread executor holds a `CeilingMutex` guard at a
//! thread ceiling across a `yield_now().await`, which returns `Pending`,
//! while the task `block_on` drives finishes at once, so no wait follows
//! the cycle. The poll cycle leaves the executor's thread holding the
//! guard, which raises `BlockedUnderLock`: the expected fault ends the
//! test successfully, and the return from `block_on` or the task's
//! resumption fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingMutex;
use scars::task::{ThreadExecutor, task_pool::TaskPool, yield_now};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const RUNNER_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = Priority::thread(5);

static MUTEX: CeilingMutex<u32, CEILING> = CeilingMutex::new(0);
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type HolderF = impl core::future::Future<Output = ()>;
static HOLDER_POOL: TaskPool<HolderF, 1> = TaskPool::new();

type RootF = impl core::future::Future<Output = ()>;
static ROOT_POOL: TaskPool<RootF, 1> = TaskPool::new();

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

#[define_opaque(HolderF)]
fn holder() -> HolderF {
    async {
        let mut guard = MUTEX.lock();
        *guard += 1;
        yield_now().await;
        drop(guard);
        scars_test::test_fail()
    }
}

#[define_opaque(RootF)]
fn root() -> RootF {
    async {}
}

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init().build();
            let _ = executor.spawn(HOLDER_POOL.alloc().unwrap().attach(holder));
            executor.block_on(ROOT_POOL.alloc().unwrap().attach(root));
            scars_test::test_fail()
        })
        .start();
}
