//! Barrier waits on an event-handler executor against an
//! interrupt-context notifier above the executor's priority. A host
//! pthread pends IRQ0 repeatedly; the handler deposits the units pended
//! since its last run under the interrupt lock and notifies one waiter
//! per unit. Two tasks take units under a short deadline, and a thread
//! spawns and aborts a third taker over and over, so cancellations,
//! timeouts and aborts race the wakes. Every unit is taken.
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
use scars::task::{EventHandlerExecutor, task_pool::TaskPool, timeout};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(3);
const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const CHURNER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);
const WAKE: scars::events::Events = 1 << 0;

const UNITS: u32 = 400;
const WAIT: Duration = Duration::from_micros(300);

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static COUNT: Protected<u32, CoreInterruptLock> = Protected::new(0);
static READY: Notify<CoreInterruptLock> = Notify::new();
static TAKEN: AtomicU32 = AtomicU32::new(0);
/// Units pended and not yet deposited: pends before the handler runs
/// coalesce into one run.
static PENDED: AtomicU32 = AtomicU32::new(0);

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

type TakerF = impl core::future::Future<Output = ()> + Send;
static TAKER_POOL: TaskPool<TakerF, 3> = TaskPool::new();

type ChurnerF = impl ThreadFn;
static CHURNER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CHURNER: Thread<CHURNER_PRIORITY, ChurnerF> = Thread::new("churner");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

/// Records a taken unit; the last one ends the test.
fn took() {
    if TAKEN.fetch_add(1, Ordering::SeqCst) + 1 == UNITS {
        assert_eq!(COUNT.with(|_, c| *c), 0);
        scars_test::test_succeed();
    }
}

async fn take() {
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

#[define_opaque(TakerF)]
fn taker() -> TakerF {
    async {
        loop {
            if timeout(WAIT, take()).await.is_ok() {
                took();
            }
        }
    }
}

#[scars::init]
#[define_opaque(HandlerF, ChurnerF, WatchdogF)]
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
            for _ in 0..UNITS {
                PENDED.fetch_add(1, Ordering::SeqCst);
                pend_interrupt(Interrupt::IRQ0 as u16);
                std::thread::sleep(core::time::Duration::from_micros(500));
            }
        })
        .expect("depositor thread spawn");

    let executor = EXECUTOR.init().publish().build();
    let _ = executor.spawn(TAKER_POOL.alloc().unwrap().attach(taker));
    let _ = executor.spawn(TAKER_POOL.alloc().unwrap().attach(taker));
    executor.send_events(WAKE);

    CHURNER
        .init(CHURNER_STACK.init())
        .attach(move || {
            loop {
                let handle = executor.spawn(TAKER_POOL.alloc().unwrap().attach(taker));
                scars::delay(Duration::from_micros(700));
                handle.abort();
                scars::delay(Duration::from_micros(100));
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
