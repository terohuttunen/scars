//! `block_on` on a thread executor from a thread other than its owner
//! raises `ExecutorOwnerViolation`. Exercises the fault hook: the expected
//! fault ends the test successfully, and returning from `block_on` fails it.
//!
//! OWNER runs first and parks, so its executor exists while FOREIGN runs.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use core::sync::atomic::{AtomicPtr, Ordering};
use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::task::{ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use static_cell::StaticCell;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const OWNER_PRIORITY: Priority = Priority::thread(7);
const FOREIGN_PRIORITY: Priority = Priority::thread(3);

type OwnerF = impl ThreadFn;
type ForeignF = impl ThreadFn;

static OWNER_STACK: Stack<STACK_SIZE> = Stack::new();
static OWNER: Thread<OWNER_PRIORITY, OwnerF> = Thread::new("owner");
static FOREIGN_STACK: Stack<STACK_SIZE> = Stack::new();
static FOREIGN: Thread<FOREIGN_PRIORITY, ForeignF> = Thread::new("foreign");

static EXECUTOR: StaticCell<ThreadExecutor> = StaticCell::new();
static EXECUTOR_PTR: AtomicPtr<ThreadExecutor> = AtomicPtr::new(core::ptr::null_mut());

type TaskF = impl Future<Output = u32>;
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

#[define_opaque(TaskF)]
fn task() -> TaskF {
    async { 1 }
}

#[scars::init]
#[define_opaque(OwnerF, ForeignF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    OWNER
        .init(OWNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init_with(ThreadExecutor::new);
            EXECUTOR_PTR.store(executor, Ordering::Release);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    FOREIGN
        .init(FOREIGN_STACK.init())
        .attach(|| {
            // SAFETY: OWNER wrote the pointer before parking, and the
            // executor lives in a static. The reference crosses threads
            // only to show that the executor rejects it.
            let executor: &'static ThreadExecutor =
                unsafe { &*EXECUTOR_PTR.load(Ordering::Acquire) };
            // Not the owner: must raise ExecutorOwnerViolation.
            let _ = executor.block_on(POOL.alloc().unwrap().attach(task));
            scars_test::test_fail()
        })
        .start();
}
