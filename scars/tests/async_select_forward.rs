//! A wake consumed by a `select` arm that loses reaches the next waiter.
//! A selector queues on two notifies; both are notified in one poll
//! cycle, so both of its entries are popped before it is polled. The
//! selector takes the first value and drops the second arm; a second
//! task queued behind it on the second notify takes the second value.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{BarrierResult, CoreInterruptLock, Notify, Protected};
use scars::task::{Either, EventHandlerExecutor, Sleep, select, task_pool::TaskPool};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const WAKE: scars::events::Events = 1 << 0;

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();

static FIRST: Protected<u32, CoreInterruptLock> = Protected::new(0);
static FIRST_NOTIFY: Notify<CoreInterruptLock> = Notify::new();
static SECOND: Protected<u32, CoreInterruptLock> = Protected::new(0);
static SECOND_NOTIFY: Notify<CoreInterruptLock> = Notify::new();
static STAGE: AtomicU32 = AtomicU32::new(0);

type SelectorF = impl core::future::Future<Output = ()>;
type WaiterF = impl core::future::Future<Output = ()>;
type NotifierF = impl core::future::Future<Output = ()>;
static SELECTOR_POOL: TaskPool<SelectorF, 1> = TaskPool::new();
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
static NOTIFIER_POOL: TaskPool<NotifierF, 1> = TaskPool::new();

async fn take(
    data: &'static Protected<u32, CoreInterruptLock>,
    notify: &'static Notify<CoreInterruptLock>,
) -> u32 {
    data.async_with_barrier(|_, d| {
        if *d > 0 {
            let v = *d;
            *d = 0;
            BarrierResult::Done(v)
        } else {
            BarrierResult::Wait(notify.async_arm())
        }
    })
    .await
}

#[define_opaque(SelectorF)]
fn selector() -> SelectorF {
    async {
        match select(take(&FIRST, &FIRST_NOTIFY), take(&SECOND, &SECOND_NOTIFY)).await {
            Either::First(v) => {
                assert_eq!(v, 1);
                STAGE.store(1, Ordering::SeqCst);
            }
            Either::Second(_) => panic!("FIRST was deposited first"),
        }
    }
}

#[define_opaque(WaiterF)]
fn waiter() -> WaiterF {
    async {
        let v = take(&SECOND, &SECOND_NOTIFY).await;
        assert_eq!(v, 2);
        assert_eq!(STAGE.load(Ordering::SeqCst), 1);
        scars_test::test_succeed();
    }
}

#[define_opaque(NotifierF)]
fn notifier() -> NotifierF {
    async {
        // Both waiters are queued. Both deposits land in one poll, before
        // the selector is polled again.
        Sleep::sleep(Duration::from_millis(20)).await;
        FIRST.with(|_, d| *d = 1);
        FIRST_NOTIFY.notify_one();
        SECOND.with(|_, d| *d = 2);
        SECOND_NOTIFY.notify_one();
        Sleep::sleep(Duration::from_millis(200)).await;
        panic!("the wake SECOND_NOTIFY delivered to the selector was lost");
    }
}

#[scars::init]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    // The selector queues on SECOND_NOTIFY ahead of the waiter.
    let _ = executor.spawn(SELECTOR_POOL.alloc().unwrap().attach(selector));
    let _ = executor.spawn(WAITER_POOL.alloc().unwrap().attach(waiter));
    let _ = executor.spawn(NOTIFIER_POOL.alloc().unwrap().attach(notifier));
    executor.send_events(WAKE);
}
