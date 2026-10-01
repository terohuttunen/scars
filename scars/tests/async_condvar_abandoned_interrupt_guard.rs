//! A `Condvar::async_wait` dropped after its task locked the
//! `InterruptMutex` again leaves the new guard holding the mutex. The
//! wait releases the mutex on its first poll, and the other branch of
//! the `select` locks it and wins, so the dropped wait drops a guard
//! that holds nothing. An event handler raised while the new guard
//! lives runs only once the guard drops.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Events;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn, EventSender};
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::sync::{Condvar, InterruptMutex};
use scars::task::{Either, ThreadExecutor, select, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const RUNNER_PRIORITY: Priority = Priority::thread(3);
const PROBE_PRIORITY: Priority = Priority::interrupt(1);

const RAISE: Events = 1 << 0;

static LOCK: InterruptMutex<u32> = InterruptMutex::new(0);
static CVAR: Condvar = Condvar::new();
static PROBE_RAN: AtomicBool = AtomicBool::new(false);

type WaiterF = impl core::future::Future<Output = ()>;
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type ProbeF = impl EventHandlerFn;
static PROBE: EventHandler<PROBE_PRIORITY, ProbeF> = EventHandler::new();

type RunnerF = impl ThreadFn;
static RUNNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

#[define_opaque(WaiterF)]
fn waiter(probe: EventSender) -> WaiterF {
    async move {
        let first = LOCK.lock();
        let second = match select(CVAR.async_wait(first), async { LOCK.lock() }).await {
            Either::First(_) => scars_test::test_fail(),
            Either::Second(guard) => guard,
        };

        // The handler is pended; interrupts masked by the guard hold it
        // off for as long as the spin lasts.
        probe.send_events(RAISE);
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }
        if PROBE_RAN.load(Ordering::SeqCst) {
            scars::printkln!("the handler ran while the guard held the mutex");
            scars_test::test_fail();
        }

        drop(second);
        for _ in 0..100 {
            if PROBE_RAN.load(Ordering::SeqCst) {
                scars_test::test_succeed();
            }
            scars::delay(Duration::from_millis(1));
        }
        scars::printkln!("the handler did not run after the guard dropped");
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(ProbeF, RunnerF)]
fn init() {
    let probe = PROBE
        .init()
        .attach(|| PROBE_RAN.store(true, Ordering::SeqCst))
        .sender();

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(move || {
            let executor = EXECUTOR.init().build();
            executor.block_on(WAITER_POOL.alloc().unwrap().attach(|| waiter(probe)));
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();
}
