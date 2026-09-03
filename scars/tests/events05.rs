//! A timed-out wait leaves the events it collected pending.
//!
//! A `wait_all` for A|B that only ever sees A times out, reports A as the
//! progress it made, and leaves A pending -- so the same wait completes
//! once B arrives. Consuming the partial set instead would strand it,
//! since no later wait could ask for it again.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars::{EventOptions, Events, WaitEvents, WaitTimeoutError};
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const WAITER_PRIORITY: Priority = Priority::thread(3);
const SENDER_PRIORITY: Priority = Priority::thread(1);

const EVENT_A: Events = 1u32 << 0;
const EVENT_B: Events = 1u32 << 1;

type WaiterF = impl ThreadFn;
type SenderF = impl ThreadFn;

static WAITER_STACK: Stack<STACK_SIZE> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");
static SENDER_STACK: Stack<STACK_SIZE> = Stack::new();
static SENDER: Thread<SENDER_PRIORITY, SenderF> = Thread::new("sender");

static WAITER_REF: scars::sync::OnceLock<scars::ThreadRef> = scars::sync::OnceLock::new();

#[scars::init]
#[define_opaque(WaiterF, SenderF)]
fn init() {
    WAITER
        .init(WAITER_STACK.init())
        .attach(move || {
            let _ = WAITER_REF.set(unsafe { scars::ThreadRef::current() });
            let me = unsafe { scars::ThreadRef::current() };

            // A timed-out wait reports what arrived without taking it.
            me.send_events(EVENT_A);
            let mut wait = WaitEvents::with_options(EVENT_A | EVENT_B, EventOptions::wait_all());
            match wait.wait_until(Instant::now() + Duration::from_millis(20)) {
                Err(WaitTimeoutError::Timeout(collected)) => assert_eq!(collected, EVENT_A),
                Ok(_) => scars_test::test_fail(),
            }
            // A survived the timeout.
            assert_eq!(wait.peek(), EVENT_A);

            // So the same wait completes once the rest arrives.
            match wait.wait_until(Instant::now() + Duration::from_secs(5)) {
                Ok(received) => assert_eq!(received, EVENT_A | EVENT_B),
                Err(_) => scars_test::test_fail(),
            }
            assert_eq!(wait.peek(), 0);

            scars_test::test_succeed()
        })
        .start();

    SENDER
        .init(SENDER_STACK.init())
        .attach(move || {
            // Only B comes from here; the waiter seeds its own A so the
            // two timed-out waits do not depend on delivery timing.
            scars::delay(Duration::from_millis(100));
            WAITER_REF.get().unwrap().send_events(EVENT_B);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();
}
