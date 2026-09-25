//! An `AsyncMutex` contended on a thread executor. The holder task keeps
//! the guard across a wait that a lower-priority thread ends; the
//! contending task waits for the release. The executor's thread blocks
//! while both tasks wait, so the signalling thread runs, the holder
//! releases, and the contender acquires.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::sync::{AsyncMutex, BarrierResult, CorePreemptLock, Notify, Protected};
use scars::task::{ThreadExecutor, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const WATCHDOG_PRIORITY: Priority = Priority::thread(4);
const RUNNER_PRIORITY: Priority = Priority::thread(3);
const SIGNALLER_PRIORITY: Priority = Priority::thread(2);

static COUNTER: AsyncMutex<u32> = AsyncMutex::new(0);
static SIGNALLED: Protected<bool, CorePreemptLock> = Protected::new(false);
static SIGNAL: Notify<CorePreemptLock> = Notify::new();
static DONE: AtomicBool = AtomicBool::new(false);

type HolderF = impl core::future::Future<Output = ()>;
static HOLDER_POOL: TaskPool<HolderF, 1> = TaskPool::new();
type ContenderF = impl core::future::Future<Output = ()>;
static CONTENDER_POOL: TaskPool<ContenderF, 1> = TaskPool::new();
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<STACK_SIZE> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

type SignallerF = impl ThreadFn;
static SIGNALLER_STACK: Stack<STACK_SIZE> = Stack::new();
static SIGNALLER: Thread<SIGNALLER_PRIORITY, SignallerF> = Thread::new("signaller");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<STACK_SIZE> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[define_opaque(HolderF)]
fn holder() -> HolderF {
    async move {
        let mut guard = COUNTER.lock().await;
        SIGNALLED
            .async_with_barrier(|_, signalled| {
                if *signalled {
                    BarrierResult::Done(())
                } else {
                    BarrierResult::Wait(SIGNAL.async_arm())
                }
            })
            .await;
        *guard += 1;
    }
}

#[define_opaque(ContenderF)]
fn contender() -> ContenderF {
    async move {
        let mut guard = COUNTER.lock().await;
        assert_eq!(*guard, 1);
        *guard += 1;
    }
}

#[scars::init]
#[define_opaque(RunnerF, SignallerF, WatchdogF)]
fn init() {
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
            let holder = executor.spawn(HOLDER_POOL.alloc().unwrap().attach(holder));
            executor.block_on(CONTENDER_POOL.alloc().unwrap().attach(contender));
            assert!(holder.is_finished());
            DONE.store(true, Ordering::SeqCst);
            scars_test::test_succeed();
        })
        .start();
}
