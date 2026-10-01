//! A `Condvar::async_wait` dropped after its task locked the
//! `CeilingMutex` again leaves the new guard holding the mutex. The
//! wait releases the mutex on its first poll, and the other branch of
//! the `select` locks it and wins, so the dropped wait drops a guard
//! that holds nothing. A thread at the ceiling woken while the new
//! guard lives runs only once the guard drops.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::events::EventSender;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::sync::{CeilingMutex, Condvar};
use scars::task::{Either, ThreadExecutor, select, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars::{Events, WaitEvents};
use scars_test::stack;

const RUNNER_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = Priority::thread(4);
/// At the ceiling: above the runner, and held off by the mutex.
const PROBE_PRIORITY: Priority = Priority::thread(4);

const WAKE: Events = 1 << 0;

static LOCK: CeilingMutex<u32, CEILING> = CeilingMutex::new(0);
static CVAR: Condvar = Condvar::new();
static PROBE_RAN: AtomicBool = AtomicBool::new(false);

type WaiterF = impl core::future::Future<Output = ()>;
static WAITER_POOL: TaskPool<WaiterF, 1> = TaskPool::new();
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

type ProbeF = impl ThreadFn;
static PROBE_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static PROBE: Thread<PROBE_PRIORITY, ProbeF> = Thread::new("probe");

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

        // The probe is ready; the ceiling the guard holds keeps it from
        // preempting the runner.
        probe.send_events(WAKE);
        if PROBE_RAN.load(Ordering::SeqCst) {
            scars::printkln!("the probe ran while the guard held the mutex");
            scars_test::test_fail();
        }

        drop(second);
        for _ in 0..100 {
            if PROBE_RAN.load(Ordering::SeqCst) {
                scars_test::test_succeed();
            }
            scars::delay(Duration::from_millis(1));
        }
        scars::printkln!("the probe did not run after the guard dropped");
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(ProbeF, RunnerF)]
fn init() {
    // Above the runner: blocked in its wait before the runner starts.
    let probe = PROBE
        .init(PROBE_STACK.init())
        .attach(|| {
            WaitEvents::with_events(WAKE).wait();
            PROBE_RAN.store(true, Ordering::SeqCst);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start()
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
