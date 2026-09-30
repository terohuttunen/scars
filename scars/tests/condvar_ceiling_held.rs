#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::CeilingChannel;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::sync::{CeilingCondvar, CeilingMutex};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const WAITER_PRIORITY: Priority = Priority::thread(3);
const PEER_PRIORITY: Priority = Priority::thread(5);
const NOTIFIER_PRIORITY: Priority = Priority::thread(6);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

// Strictly above PEER_PRIORITY, so holding MUTEX must mask PEER out.
const CEILING: Priority = Priority::thread(7);
const CHANNEL_CEILING: Priority = WAITER_PRIORITY;

type WaiterF = impl ThreadFn;
type PeerF = impl ThreadFn;
type NotifierF = impl ThreadFn;
type CheckerF = impl ThreadFn;

static WAITER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");
static PEER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static PEER: Thread<PEER_PRIORITY, PeerF> = Thread::new("peer");
static NOTIFIER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static NOTIFIER: Thread<NOTIFIER_PRIORITY, NotifierF> = Thread::new("notifier");
static CHECKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

static MUTEX: CeilingMutex<bool, CEILING> = CeilingMutex::new(false);
static CVAR: CeilingCondvar<CEILING> = CeilingCondvar::new();

static PEER_RAN: AtomicBool = AtomicBool::new(false);

/// The guard returned by `Condvar::wait*` holds the ceiling lock.
///
/// PEER's priority sits strictly between WAITER's base priority and the
/// mutex ceiling, and its alarm expires while WAITER is inside the
/// critical section that follows `wait_while`. Under IPCP that section
/// runs at CEILING, so PEER stays ready but unscheduled until the guard
/// drops.
///
/// Spawn order is load-bearing: each `.start()` from init (idle context)
/// preempts to the newly-spawned thread, which runs until it blocks.
#[scars::init]
#[define_opaque(WaiterF, PeerF, NotifierF, CheckerF)]
fn init() {
    static DONE_CHANNEL: CeilingChannel<u8, 1, CHANNEL_CEILING> = CeilingChannel::new();
    let (done_tx, done_rx) = DONE_CHANNEL.split();

    let start = Instant::now();
    let notify_time = start + Duration::from_millis(20);
    let peer_wake = start + Duration::from_millis(50);
    let section_end = start + Duration::from_millis(100);

    WAITER
        .init(WAITER_STACK.init())
        .attach(move || {
            let guard = MUTEX.lock();
            let guard = CVAR.wait_while(guard, |flagged| !*flagged);

            // PEER's alarm fires during this spin. PEER is below
            // CEILING, so it must not preempt.
            while Instant::now() < section_end {}
            assert!(
                !PEER_RAN.load(Ordering::SeqCst),
                "peer ran inside the ceiling-protected section"
            );

            drop(guard);
            done_tx.send(0);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    PEER.init(PEER_STACK.init())
        .attach(move || {
            scars::delay_until(peer_wake);
            PEER_RAN.store(true, Ordering::SeqCst);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    NOTIFIER
        .init(NOTIFIER_STACK.init())
        .attach(move || {
            scars::delay_until(notify_time);
            *MUTEX.lock() = true;
            CVAR.notify_one();
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            assert_eq!(done_rx.recv(), 0);
            // PEER outranks this thread, so it runs as soon as WAITER
            // drops the guard.
            assert!(
                PEER_RAN.load(Ordering::SeqCst),
                "peer never ran after the ceiling was released"
            );
            scars_test::test_succeed()
        })
        .start();
}
