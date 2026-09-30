//! A task on an event-handler executor on core 1 that sends its
//! executor an event wakes again for it, with no send from core 0. The
//! task re-sends until it has woken `ROUNDS` times; one send from the
//! driver thread on core 0 starts it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Events;
use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::task::{EventHandlerExecutor, LocalExecutor, WaitForEvents, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const DRIVER_PRIORITY: Priority = Priority::thread(2);
const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);

const ROUNDS: u32 = 8;
const AGAIN: Events = 1 << 0;

static RUNS: AtomicU32 = AtomicU32::new(0);

type DriverF = impl ThreadFn;
type TaskF = impl core::future::Future<Output = ()> + Send;

static DRIVER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static DRIVER: Thread<DRIVER_PRIORITY, DriverF, { CoreId::DEFAULT }> = Thread::new("driver");
static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY, { CoreId::new(1) }> =
    EventHandlerExecutor::new();
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

#[define_opaque(TaskF)]
fn task() -> TaskF {
    async move {
        loop {
            WaitForEvents::new(AGAIN).await;
            let runs = RUNS.fetch_add(1, Ordering::SeqCst) + 1;
            if runs < ROUNDS {
                LocalExecutor::borrow().send_events(AGAIN);
            }
        }
    }
}

#[scars::init]
#[define_opaque(DriverF)]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    let _ = executor.spawn(POOL.alloc().unwrap().attach(task));

    DRIVER
        .init(DRIVER_STACK.init())
        .attach(move || {
            executor.send_events(AGAIN);
            for _ in 0..100 {
                if RUNS.load(Ordering::SeqCst) == ROUNDS {
                    scars_test::test_succeed();
                }
                scars::delay(Duration::from_millis(10));
            }
            scars::printkln!("ran {} of {}", RUNS.load(Ordering::SeqCst), ROUNDS);
            scars_test::test_fail()
        })
        .start();
}
