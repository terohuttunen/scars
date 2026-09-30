#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::CeilingChannel;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::sync::{CeilingLock, Semaphore};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const WORKER_PRIORITY: Priority = Priority::thread(5);
const CONTROLLER_PRIORITY: Priority = Priority::thread(10);
const WATCHDOG_PRIORITY: Priority = Priority::thread(2);
const CHECKER_PRIORITY: Priority = Priority::thread(1);
const CEILING: Priority = CONTROLLER_PRIORITY;

type AF = impl ThreadFn;
type BF = impl ThreadFn;
type ControllerF = impl ThreadFn;
type WatchdogF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static A_STACK: Stack<{ stack::SMALL }> = Stack::new();
static A: Thread<WORKER_PRIORITY, AF> = Thread::new("a");
static B_STACK: Stack<{ stack::SMALL }> = Stack::new();
static B: Thread<WORKER_PRIORITY, BF> = Thread::new("b");
static CTRL_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CTRL: Thread<CONTROLLER_PRIORITY, ControllerF> = Thread::new("controller");
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");
static CHECKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

static GATE: Semaphore<CeilingLock<CEILING>> = Semaphore::new(0);
static PREEMPTED: AtomicBool = AtomicBool::new(false);

/// A preempted thread resumes ahead of its equal-priority peers. `a` and
/// `b` are released together, `a` first; `a` runs and spins while `b`
/// is ready. The controller preempts `a`, then blocks. `a` continues;
/// `b` runs after `a` blocks.
#[scars::init]
#[define_opaque(AF, BF, ControllerF, WatchdogF, CheckerF)]
fn init() {
    static ORDER_CHANNEL: CeilingChannel<u8, 4, CEILING> = CeilingChannel::new();
    let (order_tx, order_rx) = ORDER_CHANNEL.split();

    let tx = order_tx.clone();
    A.init(A_STACK.init())
        .attach(move || {
            GATE.acquire();
            tx.send(1);
            while !PREEMPTED.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
            tx.send(2);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    let tx = order_tx.clone();
    B.init(B_STACK.init())
        .attach(move || {
            GATE.acquire();
            tx.send(3);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(2000));
            scars_test::test_fail()
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            assert_eq!(order_rx.recv(), 1);
            assert_eq!(order_rx.recv(), 4);
            assert_eq!(order_rx.recv(), 2);
            assert_eq!(order_rx.recv(), 3);
            scars_test::test_succeed()
        })
        .start();

    let tx = order_tx.clone();
    CTRL.init(CTRL_STACK.init())
        .attach(move || {
            GATE.release();
            GATE.release();
            scars::delay(Duration::from_millis(50));
            tx.send(4);
            PREEMPTED.store(true, Ordering::Relaxed);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();
}
