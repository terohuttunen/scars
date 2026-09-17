//! `Protected::async_with_barrier` with `Notify::async_arm`: a task on an
//! event-handler executor waits under the same lock a thread notifies
//! through.
//!
//! Three steps on one `Protected<u32>` / `Notify` pair:
//!
//! 1. The task's barrier finds DATA empty and queues the task; the
//!    thread deposits 5 and notifies; the task takes it.
//! 2. The task's next wait is wrapped in a 10 ms `timeout` and nothing
//!    is deposited: the drop dequeues the task. A later deposit plus
//!    notify must then find no stale waiter and must not disturb the
//!    task, which is asleep.
//! 3. After the sleep the task waits again and takes the value the
//!    thread deposited in step 2, proving the dequeue left the notify
//!    consistent.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::{BarrierResult, CoreCeilingLock, Notify, Protected};
use scars::task::{EventHandlerExecutor, Sleep, combinators::timeout, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const NOTIFIER_PRIORITY: Priority = Priority::thread(3);
const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
/// Interrupt ceiling: the executor takes the lock from interrupt
/// context.
const CEILING: Priority = EXECUTOR_PRIORITY;

type NotifierF = impl ThreadFn;
type TaskF = impl core::future::Future<Output = ()>;

static NOTIFIER_STACK: Stack<STACK_SIZE> = Stack::new();
static NOTIFIER: Thread<NOTIFIER_PRIORITY, NotifierF> = Thread::new("notifier");
static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

static DATA: Protected<u32, CoreCeilingLock<CEILING>> = Protected::new(0);
static NOTIFY: Notify<CoreCeilingLock<CEILING>> = Notify::new();

async fn take() -> u32 {
    DATA.async_with_barrier(|key, d, cx| {
        if *d > 0 {
            let v = *d;
            *d = 0;
            BarrierResult::Done(v)
        } else {
            BarrierResult::Wait(NOTIFY.async_arm(key, cx))
        }
    })
    .await
}

fn deposit(v: u32) {
    DATA.with(|_, d| *d = v);
    NOTIFY.notify_one();
}

#[scars::init]
#[define_opaque(NotifierF, TaskF)]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    let task = POOL.alloc().unwrap().attach(|| async move {
        // 1. Queued before the deposit.
        assert_eq!(take().await, 5);
        // 2. Queued, then dropped by the timeout with nothing deposited.
        assert!(timeout(Duration::from_millis(10), take()).await.is_err());
        Sleep::sleep(Duration::from_millis(30)).await;
        // 3. Deposited while asleep: found on the first pass.
        assert_eq!(take().await, 7);
        scars_test::test_succeed();
    });
    let _ = executor.spawn(task);

    NOTIFIER
        .init(NOTIFIER_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(5));
            deposit(5);
            // Past the task's timeout, during its sleep.
            scars::delay(Duration::from_millis(25));
            deposit(7);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();
}
