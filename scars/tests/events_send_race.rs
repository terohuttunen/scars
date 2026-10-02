//! A thread's `send_events` to a waiting thread of its core decides the
//! wake from the waiter's published `WaitEvents`. An interrupt that wakes
//! the waiter inside that decision lets the waiter take the event and
//! wait again, and the decision must not resume the new wait: an
//! indefinite `wait` returns with its event alone.
//!
//! A sender thread below the waiter sends the event in a loop, after a
//! varying delay, and a timer sends it every `PERIOD` from interrupt
//! context. The waiter takes it in a loop for `RUN`, and fails the test
//! on a return without it. An interrupt lands inside the sender's
//! decision by timing alone, so the test runs for a fixed time.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars::timer::{TimerSet, TimerTuple};
use scars::{EventOptions, Events, WaitEvents};
use scars_test::stack;

const WAITER_PRIORITY: Priority = Priority::thread(5);
const SENDER_PRIORITY: Priority = Priority::thread(3);
const TIMER_PRIORITY: Priority = Priority::interrupt(1);

const EVENT: Events = 1 << 0;
const PERIOD: Duration = Duration::from_millis(1);
const RUN: Duration = Duration::from_secs(5);

type WaiterF = impl ThreadFn;
static WAITER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");

type SenderF = impl ThreadFn;
static SENDER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static SENDER: Thread<SENDER_PRIORITY, SenderF> = Thread::new("sender");

type TimersF = impl TimerTuple;
static TIMERS: TimerSet<TIMER_PRIORITY, TimersF> = TimerSet::new();

#[scars::init]
#[define_opaque(WaiterF, SenderF, TimersF)]
fn init() {
    let waiter = WAITER
        .init(WAITER_STACK.init())
        .attach(|| {
            let end = Instant::now() + RUN;
            while Instant::now() < end {
                let events = WaitEvents::with_options(EVENT, EventOptions::wait_any()).wait();
                if events & EVENT == 0 {
                    scars_test::test_fail()
                }
            }
            scars_test::test_succeed()
        })
        .start();

    let (timer,) = TIMERS.init().attach((move |deadline| {
        waiter.send_events(EVENT);
        Some(deadline + PERIOD)
    },));
    timer.arm(Instant::now() + PERIOD);

    SENDER
        .init(SENDER_STACK.init())
        .attach(move || {
            let mut jitter: u32 = 1;
            loop {
                // A varying delay moves the send across the timer's
                // period, so an interrupt lands at every offset of it.
                jitter = jitter.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                for _ in 0..(jitter >> 25) {
                    core::hint::spin_loop();
                }
                waiter.send_events(EVENT);
            }
        })
        .start();
}
