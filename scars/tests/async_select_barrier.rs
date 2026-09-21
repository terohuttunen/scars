//! `select` over two `Protected::async_with_barrier` waits armed on two
//! notifies. A first select under a `timeout` finds nothing and is
//! dropped with both entries queued; a second select takes the value
//! deposited into the second notify.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::{BarrierResult, CoreInterruptLock, Notify, Protected};
use scars::task::{Either, EventHandlerExecutor, Sleep, select, task_pool::TaskPool, timeout};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const WAKE: scars::events::Events = 1 << 0;

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();

static FIRST: Protected<u32, CoreInterruptLock> = Protected::new(0);
static FIRST_NOTIFY: Notify<CoreInterruptLock> = Notify::new();
static SECOND: Protected<u32, CoreInterruptLock> = Protected::new(0);
static SECOND_NOTIFY: Notify<CoreInterruptLock> = Notify::new();

type WaiterF = impl core::future::Future<Output = ()>;
type NotifierF = impl core::future::Future<Output = ()>;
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

#[define_opaque(WaiterF)]
fn waiter() -> WaiterF {
    async {
        let timed_out = timeout(
            Duration::from_millis(5),
            select(take(&FIRST, &FIRST_NOTIFY), take(&SECOND, &SECOND_NOTIFY)),
        )
        .await;
        assert!(timed_out.is_err());

        match select(take(&FIRST, &FIRST_NOTIFY), take(&SECOND, &SECOND_NOTIFY)).await {
            Either::Second(v) => {
                assert_eq!(v, 7);
                scars_test::test_succeed()
            }
            Either::First(_) => panic!("FIRST had no value"),
        }
    }
}

#[define_opaque(NotifierF)]
fn notifier() -> NotifierF {
    async {
        Sleep::sleep(Duration::from_millis(20)).await;
        SECOND.with(|_, d| *d = 7);
        SECOND_NOTIFY.notify_one();
        Sleep::sleep(Duration::from_millis(200)).await;
        panic!("waiter was not resumed by SECOND_NOTIFY.notify_one");
    }
}

#[scars::init]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    let _ = executor.spawn(WAITER_POOL.alloc().unwrap().attach(waiter));
    let _ = executor.spawn(NOTIFIER_POOL.alloc().unwrap().attach(notifier));
    executor.send_events(WAKE);
}
