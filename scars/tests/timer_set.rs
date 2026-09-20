//! Three timers of a [`TimerSet`] share one kernel timer: a periodic
//! timer whose closure re-arms it by return value and stops after three
//! runs, a one-shot between its second and third run, and a one-shot
//! cancelled before its deadline. The closures report through a channel
//! to a checker thread, which asserts the delivery order and that nothing
//! follows the last run.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::TryRecvError;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars::timer::{TimerSet, TimerTuple};
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const TIMER_PRIORITY: Priority = Priority::interrupt(1);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

const CAPACITY: usize = 8;
const CEILING: Priority = TIMER_PRIORITY;

const PERIODIC: u32 = 1;
const ONE_SHOT: u32 = 2;
const CANCELLED: u32 = 3;

const PERIOD: Duration = Duration::from_millis(100);
const PERIODIC_RUNS: u32 = 3;

type TimersF = impl TimerTuple;
type CheckerF = impl ThreadFn;

static TIMERS: TimerSet<TIMER_PRIORITY, TimersF> = TimerSet::new();
static PERIODIC_RUN: AtomicU32 = AtomicU32::new(0);

static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER_THREAD: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(TimersF, CheckerF)]
fn init() {
    let (sender, receiver) = make_channel!(u32, CAPACITY, CEILING);

    let periodic_sender = sender.clone();
    let one_shot_sender = sender.clone();
    let cancelled_sender = sender;
    let (periodic, one_shot, cancelled) = TIMERS.init().attach((
        move |deadline| {
            // try_send: blocking is forbidden in interrupt context.
            let _ = periodic_sender.try_send(PERIODIC);
            let run = PERIODIC_RUN.fetch_add(1, Ordering::SeqCst) + 1;
            (run < PERIODIC_RUNS).then(|| deadline + PERIOD)
        },
        move |_| {
            let _ = one_shot_sender.try_send(ONE_SHOT);
            None
        },
        move |_| {
            let _ = cancelled_sender.try_send(CANCELLED);
            None
        },
    ));

    let now = Instant::now();
    periodic.arm(now + PERIOD);
    one_shot.arm(now + PERIOD * 2u32 + PERIOD / 2u32);
    cancelled.arm(now + PERIOD / 2u32);
    cancelled.cancel();
    assert!(periodic.is_armed());
    assert!(one_shot.is_armed());
    assert!(!cancelled.is_armed());

    CHECKER_THREAD
        .init(CHECKER_STACK.init())
        .attach(move || {
            for expected in [PERIODIC, PERIODIC, ONE_SHOT, PERIODIC] {
                assert_eq!(receiver.recv(), expected);
            }

            // The periodic closure returned `None` on its third run and
            // the one-shots are spent, so nothing more arrives.
            scars::delay(PERIOD * 4u32);
            assert_eq!(receiver.try_recv(), Err(TryRecvError::Empty));
            assert_eq!(PERIODIC_RUN.load(Ordering::SeqCst), PERIODIC_RUNS);
            assert!(!periodic.is_armed());
            assert!(!one_shot.is_armed());
            scars_test::test_succeed()
        })
        .start();
}
