//! Barrier waits against an interrupt-context notifier. A host pthread
//! pends IRQ0 repeatedly; the handler deposits the units pended since
//! its last run under the interrupt lock and notifies one waiter per
//! unit. Two tasks on a thread executor and one thread take units,
//! every wait under a short deadline, so cancellations and timeouts
//! race the wakes. Every unit is taken.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{BarrierResult, CoreInterruptLock, Notify, Protected};
use scars::task::{ThreadExecutor, task_pool::TaskPool, timeout};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(3);
const RUNNER_PRIORITY: Priority = Priority::thread(3);
const TAKER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

const DEPOSITS: u32 = 400;
const WAIT: Duration = Duration::from_micros(300);

static COUNT: Protected<u32, CoreInterruptLock> = Protected::new(0);
static READY: Notify<CoreInterruptLock> = Notify::new();
static TAKEN: AtomicU32 = AtomicU32::new(0);
/// Units pended and not yet deposited: pends before the handler runs
/// coalesce into one run.
static PENDED: AtomicU32 = AtomicU32::new(0);

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

type TaskTakerF = impl core::future::Future<Output = ()>;
static TAKER_POOL: TaskPool<TaskTakerF, 2> = TaskPool::new();
type MainF = impl core::future::Future<Output = ()>;
static MAIN_POOL: TaskPool<MainF, 1> = TaskPool::new();
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

type ThreadTakerF = impl ThreadFn;
static TAKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static TAKER: Thread<TAKER_PRIORITY, ThreadTakerF> = Thread::new("taker");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

/// Records a taken unit; the last one ends the test.
fn took() {
    if TAKEN.fetch_add(1, Ordering::SeqCst) + 1 == DEPOSITS {
        assert_eq!(COUNT.with(|_, c| *c), 0);
        scars_test::test_succeed();
    }
}

async fn async_take() {
    COUNT
        .async_with_barrier(|_, c| {
            if *c > 0 {
                *c -= 1;
                BarrierResult::Done(())
            } else {
                BarrierResult::Wait(READY.async_arm())
            }
        })
        .await
}

#[define_opaque(TaskTakerF)]
fn task_taker() -> TaskTakerF {
    async {
        loop {
            if timeout(WAIT, async_take()).await.is_ok() {
                took();
            }
        }
    }
}

#[define_opaque(MainF)]
fn main_task() -> MainF {
    async {
        // Both takers share this executor; this task keeps `block_on`
        // running for as long as they do.
        core::future::pending::<()>().await
    }
}

#[scars::init]
#[define_opaque(HandlerF, RunnerF, ThreadTakerF, WatchdogF)]
fn init() {
    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| {
            let units = PENDED.swap(0, Ordering::SeqCst);
            COUNT.with(|_, c| *c += units);
            for _ in 0..units {
                READY.notify_one();
            }
        })
        .enable();

    std::thread::Builder::new()
        .name("depositor".into())
        .spawn(|| {
            std::thread::sleep(core::time::Duration::from_millis(20));
            for _ in 0..DEPOSITS {
                PENDED.fetch_add(1, Ordering::SeqCst);
                pend_interrupt(Interrupt::IRQ0 as u16);
                std::thread::sleep(core::time::Duration::from_micros(500));
            }
        })
        .expect("depositor thread spawn");

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let executor = EXECUTOR.init().build();
            let _ = executor.spawn(TAKER_POOL.alloc().unwrap().attach(task_taker));
            let _ = executor.spawn(TAKER_POOL.alloc().unwrap().attach(task_taker));
            executor.block_on(MAIN_POOL.alloc().unwrap().attach(main_task));
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    TAKER
        .init(TAKER_STACK.init())
        .attach(|| {
            loop {
                let deadline = Instant::now() + WAIT;
                let taken = COUNT.with_barrier_until(deadline, |key, c| {
                    if *c > 0 {
                        *c -= 1;
                        BarrierResult::Done(())
                    } else {
                        BarrierResult::Wait(READY.arm(key))
                    }
                });
                if taken.is_ok() {
                    took();
                }
            }
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_secs(5));
            scars_test::test_fail()
        })
        .start();
}
