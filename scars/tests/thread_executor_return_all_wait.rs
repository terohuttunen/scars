//! A `return_all` wait in a task of a thread executor returns the events
//! pending but the executor's wakeup event, and the executor polls a task
//! woken before the wait. The root task spawns a child: the spawn queues
//! it for the next poll cycle and sends the thread the wakeup event. The
//! root sends itself an event and takes every pending event with a
//! `return_all` wait, then joins the child; a watchdog fails the test if
//! the child is never polled.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::Future;
use scars::events::Events;
use scars::prelude::*;
use scars::task::{LocalExecutor, ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::Duration;
use scars::{Stack, WaitEvents};
use scars_test::stack;

const RUNNER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

/// The event the root sends itself and waits for.
const OWN: Events = 1 << 0;

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type ChildF = impl Future<Output = u32>;
static CHILD_POOL: TaskPool<ChildF, 1> = TaskPool::new();

type RootF = impl Future<Output = u32>;
static ROOT_POOL: TaskPool<RootF, 1> = TaskPool::new();

#[define_opaque(ChildF)]
fn child() -> ChildF {
    async { 7 }
}

#[define_opaque(RootF)]
fn root() -> RootF {
    async {
        let join = LocalExecutor::spawn(CHILD_POOL.alloc().unwrap().attach(child));

        // SAFETY: the root runs in the runner thread's poll cycle.
        unsafe { ThreadRef::current() }.send_events(OWN);
        let mut wait = WaitEvents::builder().events(OWN).return_all().build();
        assert_eq!(wait.wait(), OWN);

        join.await
    }
}

#[scars::init]
#[define_opaque(RunnerF, WatchdogF)]
fn init() {
    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init().build();
            let output = executor.block_on(ROOT_POOL.alloc().unwrap().attach(root));
            assert_eq!(output, 7);
            scars_test::test_succeed()
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(100));
            scars::printkln!("the executor did not poll the spawned task");
            scars_test::test_fail()
        })
        .start();
}
