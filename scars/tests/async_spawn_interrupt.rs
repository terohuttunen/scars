//! Task cells claimed, spawned and released from interrupt context. A
//! host pthread pends IRQ0 every 500 µs; the handler spawns a short
//! sleeper per unit pended since its last run, from a sixteen-cell pool
//! onto an event-handler executor, and drops the handles. Two threads
//! spawn sleepers from the same pool and join them, so joins race
//! finishes and the executor's reclaim races claims from the handler.
//! A cell is free for every unit, and the joins see their outputs.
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
use scars::task::{EventHandlerExecutor, Sleep, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(3);
const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const JOINER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

const PENDS: u32 = 400;
const NAP: Duration = Duration::from_micros(200);

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
/// Ids of the sleepers spawned, from the handler and the joiners.
static SPAWNED: AtomicU32 = AtomicU32::new(0);
static HANDLER_SPAWNS: AtomicU32 = AtomicU32::new(0);
/// Units pended and not yet spawned for: pends before the handler runs
/// coalesce into one run.
static PENDED: AtomicU32 = AtomicU32::new(0);

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

type SleeperF = impl core::future::Future<Output = u32> + Send;
static POOL: TaskPool<SleeperF, 16> = TaskPool::new();

type JoinerF = impl ThreadFn;
static JOINER_STACKS: [Stack<{ stack::SMALL }>; 2] = [const { Stack::new() }; 2];
static JOINERS: [Thread<JOINER_PRIORITY, JoinerF>; 2] =
    [Thread::new("joiner0"), Thread::new("joiner1")];

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[define_opaque(SleeperF)]
fn sleeper(id: u32) -> SleeperF {
    async move {
        Sleep::sleep(NAP).await;
        id
    }
}

#[scars::init]
#[define_opaque(HandlerF, JoinerF, WatchdogF)]
fn init() {
    let executor = EXECUTOR.init().publish().build().handle();

    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(move || {
            let units = PENDED.swap(0, Ordering::SeqCst);
            for _ in 0..units {
                let id = SPAWNED.fetch_add(1, Ordering::SeqCst);
                let cell = POOL.alloc().expect("no free cell for the handler's spawn");
                let _ = executor.spawn(cell.attach(move || sleeper(id)));
            }
            if HANDLER_SPAWNS.fetch_add(units, Ordering::SeqCst) + units == PENDS {
                scars_test::test_succeed();
            }
        })
        .enable();

    std::thread::Builder::new()
        .name("pender".into())
        .spawn(|| {
            std::thread::sleep(core::time::Duration::from_millis(20));
            for _ in 0..PENDS {
                PENDED.fetch_add(1, Ordering::SeqCst);
                pend_interrupt(Interrupt::IRQ0 as u16);
                std::thread::sleep(core::time::Duration::from_micros(500));
            }
        })
        .expect("pender thread spawn");

    for (thread, stack) in JOINERS.iter().zip(JOINER_STACKS.iter()) {
        thread
            .init(stack.init())
            .attach(move || {
                loop {
                    let id = SPAWNED.fetch_add(1, Ordering::SeqCst);
                    let Some(cell) = POOL.alloc() else {
                        scars::delay(Duration::from_micros(100));
                        continue;
                    };
                    let join = executor.spawn(cell.attach(move || sleeper(id)));
                    assert_eq!(join.join(), id);
                }
            })
            .start();
    }

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_secs(5));
            scars_test::test_fail()
        })
        .start();
}
