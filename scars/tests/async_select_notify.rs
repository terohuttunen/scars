//! A task waits on two notifies at once: `select` over two
//! `Notify::async_wait` futures completes when either is notified, and
//! `join` over two completes when both have been.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{CoreInterruptLock, Notify};
use scars::task::{Either, EventHandlerExecutor, Sleep, join, select, task_pool::TaskPool};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const WAKE: scars::events::Events = 1 << 0;

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();

static FIRST: Notify<CoreInterruptLock> = Notify::new();
static SECOND: Notify<CoreInterruptLock> = Notify::new();
static STAGE: AtomicU32 = AtomicU32::new(0);

type WaiterF = impl core::future::Future<Output = ()>;
type NotifierF = impl core::future::Future<Output = ()>;
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
static NOTIFIER_POOL: TaskPool<NotifierF, 1> = TaskPool::new();

#[define_opaque(WaiterF)]
fn waiter() -> WaiterF {
    async {
        match select(FIRST.async_wait(), SECOND.async_wait()).await {
            Either::Second(()) => {}
            Either::First(()) => panic!("FIRST was not notified"),
        }
        STAGE.store(1, Ordering::SeqCst);

        // The dropped FIRST wait left nothing queued: both waits queue
        // afresh and the join completes once each has been notified.
        join(FIRST.async_wait(), SECOND.async_wait()).await;
        STAGE.store(2, Ordering::SeqCst);
        scars_test::test_succeed()
    }
}

#[define_opaque(NotifierF)]
fn notifier() -> NotifierF {
    async {
        Sleep::sleep(Duration::from_millis(20)).await;
        SECOND.notify_one();
        Sleep::sleep(Duration::from_millis(20)).await;
        assert_eq!(STAGE.load(Ordering::SeqCst), 1);
        FIRST.notify_one();
        Sleep::sleep(Duration::from_millis(20)).await;
        assert_eq!(STAGE.load(Ordering::SeqCst), 1);
        SECOND.notify_one();
        Sleep::sleep(Duration::from_millis(200)).await;
        panic!("waiter was not resumed by the notifies");
    }
}

#[scars::init]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    let _ = executor.spawn(WAITER_POOL.alloc().unwrap().attach(waiter));
    let _ = executor.spawn(NOTIFIER_POOL.alloc().unwrap().attach(notifier));
    executor.send_events(WAKE);
}
