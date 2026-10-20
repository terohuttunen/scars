//! A thread inside a section of an interrupt-ceiling lock holds off the
//! event handlers at that ceiling: a timer set at the ceiling's priority
//! whose deadline passes during the section runs its closure after the
//! section ends.
//!
//! - The checker arms the timer for 5 ms and spins inside a section of
//!   `DATA`'s lock until 20 ms.
//! - The timer's closure records whether the section was open and takes
//!   `DATA`'s lock itself.
//! - After the section the checker delays, and checks the closure ran
//!   once, outside the section.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::sync::{CeilingLock, Protected};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars::timer::{TimerSet, TimerTuple};
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

static DATA: Protected<u32, CeilingLock<HANDLER_PRIORITY>> = Protected::new(0);
/// Set while the checker's section of `DATA`'s lock is open.
static IN_SECTION: AtomicBool = AtomicBool::new(false);
/// Set by a closure run that found the section open.
static RAN_IN_SECTION: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicU32 = AtomicU32::new(0);

type TimersF = impl TimerTuple;
type CheckerF = impl ThreadFn;

static TIMERS: TimerSet<HANDLER_PRIORITY, TimersF> = TimerSet::new();
static CHECKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static CHECKER: Thread<{ Priority::thread(1) }, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(TimersF, CheckerF)]
fn init() {
    let (timer,) = TIMERS.init().attach((|_| {
        if IN_SECTION.load(Ordering::SeqCst) {
            RAN_IN_SECTION.store(true, Ordering::SeqCst);
        }
        DATA.with(|_, data| *data += 1);
        RUNS.fetch_add(1, Ordering::SeqCst);
        None
    },));

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            let start = Instant::now();
            timer.arm(start + Duration::from_millis(5));
            DATA.with(|_, _| {
                IN_SECTION.store(true, Ordering::SeqCst);
                while Instant::now() < start + Duration::from_millis(20) {}
                IN_SECTION.store(false, Ordering::SeqCst);
            });
            scars::delay(Duration::from_millis(5));

            let runs = RUNS.load(Ordering::SeqCst);
            let data = DATA.with(|_, data| *data);
            if runs != 1 || data != 1 || RAN_IN_SECTION.load(Ordering::SeqCst) {
                scars::printkln!(
                    "runs {} data {} ran in section {}",
                    runs,
                    data,
                    RAN_IN_SECTION.load(Ordering::SeqCst)
                );
                scars_test::test_fail();
            }
            scars_test::test_succeed()
        })
        .start();
}
