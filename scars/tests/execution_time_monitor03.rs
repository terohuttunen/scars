#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Events;
use scars::Stack;
use scars::prelude::*;
use scars::sync::CeilingChannel;
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::execution_time::interrupt_clock;
use scars::time::{Duration, Instant};
use scars_test::stack;

const CONTROLLER_PRIORITY: Priority = Priority::thread(10);
const WORKER_PRIORITY: Priority = Priority::thread(5);
const WATCHDOG_PRIORITY: Priority = Priority::thread(2);
const CEILING: Priority = CONTROLLER_PRIORITY;

const DONE: u8 = 1;

/// CPU the worker spins with the window open.
const BUSY: Duration = Duration::from_millis(100);
/// A budget whose crossing lies beyond the clock's range: the window
/// measures and never fires.
const BUDGET: Duration = Duration::MAX;
const OVERRUN: Events = 1;

type ControllerF = impl ThreadFn;
type WorkerF = impl ThreadFn;
type WatchdogF = impl ThreadFn;

static CONTROLLER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CONTROLLER: Thread<CONTROLLER_PRIORITY, ControllerF> = Thread::new("controller");
static WORKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WORKER: Thread<WORKER_PRIORITY, WorkerF> = Thread::new("worker");
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

/// A budget beyond the clock's range arms no alarm.
///
/// The worker opens a window under a `Duration::MAX` budget and spins for
/// `BUSY`. The predicted crossing does not fit the tick counter; the kernel
/// arms no budget alarm for it, so the spin runs without alarm interrupts:
/// the aggregate interrupt clock stays a small fraction of `BUSY`, the
/// worker's CPU clock reads close to `BUSY`, and the budget event is not
/// delivered.
#[scars::init]
#[define_opaque(ControllerF, WorkerF, WatchdogF)]
fn init() {
    static CHANNEL: CeilingChannel<u8, 2, CEILING> = CeilingChannel::new();
    let (tx, rx) = CHANNEL.split();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(3000));
            scars_test::test_fail()
        })
        .start();

    CONTROLLER
        .init(CONTROLLER_STACK.init())
        .attach(move || {
            let sender = unsafe { ThreadRef::current() }.sender();
            let tx = tx.clone();

            let worker_ref = WORKER
                .init(WORKER_STACK.init())
                .monitor(BUDGET, sender, OVERRUN)
                .attach(move || {
                    let me = unsafe { ThreadRef::current() };
                    me.restart_execution_time_monitor();
                    let t0 = Instant::now();
                    while t0.elapsed() < BUSY {
                        core::hint::spin_loop();
                    }
                    tx.send(DONE);
                    loop {
                        scars::delay(Duration::from_secs(60));
                    }
                })
                .start();

            assert_eq!(rx.recv(), DONE);

            // A budget alarm re-armed every `MONITOR_MIN_SLACK` charges the
            // interrupt clock a quarter of the spin.
            assert!(interrupt_clock() < Duration::from_millis(10));
            assert!(worker_ref.execution_time() >= Duration::from_millis(80));
            assert!(!sender.has_pending_events());

            scars_test::test_succeed()
        })
        .start();
}
