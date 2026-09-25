//! `JoinHandle::join` called from a task on a thread executor, for a task
//! on another executor. A second task on the thread executor is woken
//! while the join blocks the thread; the thread executor polls it once
//! the join returns.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::sync::{BarrierResult, CorePreemptLock, Notify, Protected};
use scars::task::{EventHandlerExecutor, JoinHandle, Sleep, ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const OTHER_EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const WATCHDOG_PRIORITY: Priority = Priority::thread(4);
const RUNNER_PRIORITY: Priority = Priority::thread(3);
const SIGNALLER_PRIORITY: Priority = Priority::thread(2);

static OTHER_EXECUTOR: EventHandlerExecutor<OTHER_EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

static SIGNALLED: Protected<bool, CorePreemptLock> = Protected::new(false);
static SIGNAL: Notify<CorePreemptLock> = Notify::new();
static DONE: AtomicBool = AtomicBool::new(false);

type SleeperF = impl core::future::Future<Output = ()>;
static SLEEPER_POOL: TaskPool<SleeperF, 1> = TaskPool::new();
type WaiterF = impl core::future::Future<Output = ()>;
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
type JoinerF = impl core::future::Future<Output = ()>;
static JOINER_POOL: TaskPool<JoinerF, 1> = TaskPool::new();

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

type SignallerF = impl ThreadFn;
static SIGNALLER_STACK: Stack<STACK_SIZE> = Stack::new();
static SIGNALLER: Thread<SIGNALLER_PRIORITY, SignallerF> = Thread::new("signaller");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<STACK_SIZE> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[define_opaque(SleeperF)]
fn sleeper() -> SleeperF {
    async {
        Sleep::sleep(Duration::from_millis(20)).await;
    }
}

#[define_opaque(WaiterF)]
fn waiter() -> WaiterF {
    async {
        SIGNALLED
            .async_with_barrier(|_, signalled| {
                if *signalled {
                    BarrierResult::Done(())
                } else {
                    BarrierResult::Wait(SIGNAL.async_arm())
                }
            })
            .await;
    }
}

#[define_opaque(JoinerF)]
fn joiner(sleeper: JoinHandle<()>, waiter: JoinHandle<()>) -> JoinerF {
    async move {
        // Blocks the thread until the sleeper finishes; the signaller
        // wakes the waiter meanwhile.
        sleeper.join();
        waiter.await;
    }
}

#[scars::init]
#[define_opaque(RunnerF, SignallerF, WatchdogF)]
fn init() {
    let other = OTHER_EXECUTOR.init().build().handle();
    let mut sleeper = Some(other.spawn(SLEEPER_POOL.alloc().unwrap().attach(sleeper)));

    SIGNALLER
        .init(SIGNALLER_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(5));
            SIGNALLED.with(|_, signalled| *signalled = true);
            SIGNAL.notify_one();
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(500));
            if !DONE.load(Ordering::SeqCst) {
                scars_test::test_fail();
            }
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(move || {
            let executor = EXECUTOR.init().build();
            let sleeper = sleeper.take().unwrap();
            let waiter = executor.spawn(WAITER_POOL.alloc().unwrap().attach(waiter));
            executor.block_on(
                JOINER_POOL
                    .alloc()
                    .unwrap()
                    .attach(move || joiner(sleeper, waiter)),
            );
            DONE.store(true, Ordering::SeqCst);
            scars_test::test_succeed();
        })
        .start();
}
