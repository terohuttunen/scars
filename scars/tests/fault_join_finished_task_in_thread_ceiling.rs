//! `join` inside a thread-ceiling section raises `BlockedUnderLock` for
//! a task that has finished, whose output the call would return without
//! a wait: a call that may block checks its caller on entry. Exercises
//! the fault hook: the expected fault ends the test successfully, and
//! returning from `join` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingLock;
use scars::task::{EventHandlerExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const JOINER_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = Priority::thread(5);

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();

type WorkerF = impl core::future::Future<Output = u32>;
static WORKER_POOL: TaskPool<WorkerF, 1> = TaskPool::new();

type JoinerF = impl ThreadFn;
static JOINER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static JOINER: Thread<JOINER_PRIORITY, JoinerF> = Thread::new("joiner");

#[define_opaque(WorkerF)]
fn worker() -> WorkerF {
    async { 42u32 }
}

#[scars::init]
#[define_opaque(JoinerF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    let handle = EXECUTOR.init().build().handle();
    JOINER
        .init(JOINER_STACK.init())
        .attach(move || {
            let join = handle.spawn(WORKER_POOL.alloc().unwrap().attach(worker));
            while !join.is_finished() {
                scars::delay(Duration::from_millis(1));
            }
            CeilingLock::<CEILING>::with(|_| {
                let _ = join.join();
            });
            scars_test::test_fail()
        })
        .start();
}
