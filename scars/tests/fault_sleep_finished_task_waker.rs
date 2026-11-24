//! Polling a `Sleep` with the waker of a finished task raises
//! `WrongWaker`. A task awaits a task that completes on its first poll,
//! then polls a pending `Sleep` with the finished task's waker, taken
//! from its handle before the spawn, while the executor still holds the
//! finished task's cell. The expected fault ends the test successfully,
//! and a return from the poll fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::{Future, Ready};
use core::pin::pin;
use core::task::{Context, Waker};
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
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
        // A waker of a finished task: must raise WrongWaker.
        let _ = sleep.as_mut().poll(&mut Context::from_waker(&waker));
        scars_test::test_fail()
    }
}

#[scars::init]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::WRONG_WAKER));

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
