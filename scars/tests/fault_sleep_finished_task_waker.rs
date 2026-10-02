//! Polling a `Sleep` with the waker of a finished task raises
//! `ForeignWaker`. A task awaits a task that completes on its first poll,
//! then polls a pending `Sleep` with the finished task's waker, taken
//! from its handle before the spawn, while the executor still holds the
//! finished task's cell. The fault hook tells a runtime error, which
//! carries the location that raised it, from a hardware fault, which
//! carries none; a return from the poll fails the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::{Future, Ready};
use core::pin::pin;
use core::task::{Context, Waker};
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::task::{EventHandlerExecutor, JoinHandle, Sleep, TaskPool};
use scars::time::Duration;

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static FINISHED_POOL: TaskPool<Ready<()>, 1> = TaskPool::new();

type SleeperF = impl Future<Output = ()>;
static SLEEPER_POOL: TaskPool<SleeperF, 1> = TaskPool::new();

#[define_opaque(SleeperF)]
fn sleeper(finished: JoinHandle<()>, waker: Waker) -> SleeperF {
    async move {
        finished.await;
        let mut sleep = pin!(Sleep::sleep(Duration::from_secs(1)));
        // A waker of a finished task: must raise ForeignWaker.
        let _ = sleep.as_mut().poll(&mut Context::from_waker(&waker));
        scars_test::test_fail()
    }
}

#[scars::init]
fn init() {
    set_fault_hook(|info| {
        if info.location.is_some() {
            scars_test::test_succeed()
        } else {
            scars_test::test_fail()
        }
    });

    let executor = EXECUTOR.init().build();
    let finished = FINISHED_POOL
        .alloc()
        .unwrap()
        .attach(|| core::future::ready(()));
    let waker = finished.as_ref().waker();
    let finished = executor.spawn(finished);
    let _ = executor.spawn(
        SLEEPER_POOL
            .alloc()
            .unwrap()
            .attach(move || sleeper(finished, waker)),
    );
}
