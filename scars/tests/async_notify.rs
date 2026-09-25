//! `Notify::async_wait` from an event-handler executor: a parked task is
//! resumed by `notify_one`, and a cancelled wait unlinks its entry so the
//! same task can wait again.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{CoreInterruptLock, Notify};
use scars::task::{EventHandlerExecutor, Sleep, task_pool::TaskPool, timeout};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const WAKE: scars::events::Events = 1 << 0;

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();

// Interrupt lock: the executor polls in interrupt context, where a
// preempt lock cannot be taken.
static NOTIFY: Notify<CoreInterruptLock> = Notify::new();
static STAGE: AtomicU32 = AtomicU32::new(0);

type WaiterF = impl core::future::Future<Output = ()>;
type NotifierF = impl core::future::Future<Output = ()>;
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
static NOTIFIER_POOL: TaskPool<NotifierF, 1> = TaskPool::new();

#[define_opaque(WaiterF)]
fn waiter() -> WaiterF {
    async {
        // Nothing notifies within the deadline, so the `async_wait`
        // future is dropped while still queued.
        let cancelled = timeout(Duration::from_millis(5), NOTIFY.async_wait()).await;
        assert!(cancelled.is_err());
        STAGE.store(1, Ordering::SeqCst);

        // Waiting again reuses this task's single wait entry, which
        // only works if the cancelled wait unlinked it.
        NOTIFY.async_wait().await;
        STAGE.store(2, Ordering::SeqCst);

        scars_test::test_succeed();
    }
}

#[define_opaque(NotifierF)]
fn notifier() -> NotifierF {
    async {
        // Let the first wait time out and the second one queue.
        Sleep::sleep(Duration::from_millis(50)).await;
        assert_eq!(STAGE.load(Ordering::SeqCst), 1);
        NOTIFY.notify_one();

        Sleep::sleep(Duration::from_millis(200)).await;
        panic!("waiter was not resumed by notify_one");
    }
}

#[scars::init]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    let _ = executor.spawn(WAITER_POOL.alloc().unwrap().attach(waiter));
    let _ = executor.spawn(NOTIFIER_POOL.alloc().unwrap().attach(notifier));
    executor.send_events(WAKE);
}
