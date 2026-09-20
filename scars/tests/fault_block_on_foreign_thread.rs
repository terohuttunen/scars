//! `block_on` on a thread executor from a thread other than its owner
//! raises `ExecutorOwnerViolation`. Exercises the fault hook: the expected
//! fault ends the test successfully, and returning from `block_on` fails it.
//!
//! OWNER runs first and parks, so its executor exists while FOREIGN runs.
//! The handle is `!Send`; the test smuggles it through a static to show
//! that the executor rejects the foreign thread at run time as well.
#![no_std]
#![no_main]
#![feature(sync_unsafe_cell)]
#![feature(type_alias_impl_trait)]

use core::cell::SyncUnsafeCell;
use core::future::Future;
use core::mem::MaybeUninit;
use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::task::{ThreadExecutor, ThreadExecutorHandle, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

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

static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

/// The smuggling route: a `!Sync` handle in a static.
struct Smuggled(SyncUnsafeCell<MaybeUninit<ThreadExecutorHandle>>);
// SAFETY: written by OWNER before FOREIGN runs, read by FOREIGN alone.
unsafe impl Sync for Smuggled {}
static HANDLE: Smuggled = Smuggled(SyncUnsafeCell::new(MaybeUninit::uninit()));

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
            // SAFETY: written before FOREIGN, at the lower priority, runs.
            unsafe { (*HANDLE.0.get()).write(EXECUTOR.init().build()) };
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    FOREIGN
        .init(FOREIGN_STACK.init())
        .attach(|| {
            // SAFETY: OWNER wrote the handle before parking. The handle
            // crosses threads only to show that the executor rejects it.
            let executor = unsafe { (*HANDLE.0.get()).assume_init_ref() };
            // Not the owner: must raise ExecutorOwnerViolation.
            let _ = executor.block_on(POOL.alloc().unwrap().attach(task));
            scars_test::test_fail()
        })
        .start();
}
