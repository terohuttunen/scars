//! An event that arrives after a wait's deadline but before the waiter
//! returns completes the wait.
//!
//! The waiter's deadline and the sender's delay expire at the same
//! instant; the sender outranks the waiter, so it runs first and sends
//! the event to a waiter whose timer wake has already run.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::sync::OnceLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars::{Events, ThreadRef, WaitEvents, WaitTimeoutError};
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const WAITER_PRIORITY: Priority = Priority::thread(1);
const SENDER_PRIORITY: Priority = Priority::thread(3);

const EVENT: Events = 1u32 << 0;

type WaiterF = impl ThreadFn;
type SenderF = impl ThreadFn;

static WAITER_STACK: Stack<STACK_SIZE> = Stack::new();
static WAITER: Thread<WAITER_PRIORITY, WaiterF> = Thread::new("waiter");
static SENDER_STACK: Stack<STACK_SIZE> = Stack::new();
static SENDER: Thread<SENDER_PRIORITY, SenderF> = Thread::new("sender");

static WAITER_REF: OnceLock<ThreadRef> = OnceLock::new();
static DEADLINE: OnceLock<Instant> = OnceLock::new();

#[scars::init]
#[define_opaque(WaiterF, SenderF)]
fn init() {
    let _ = DEADLINE.set(Instant::now() + Duration::from_millis(100));

    WAITER
        .init(WAITER_STACK.init())
        .attach(move || {
            let _ = WAITER_REF.set(unsafe { ThreadRef::current() });
            let mut wait = WaitEvents::with_events(EVENT);
            match wait.wait_until(*DEADLINE.get().unwrap()) {
                Ok(received) => assert_eq!(received, EVENT),
                Err(WaitTimeoutError::Timeout(_)) => scars_test::test_fail(),
            }
            assert_eq!(wait.peek(), 0);
            scars_test::test_succeed()
        })
        .start();

    SENDER
        .init(SENDER_STACK.init())
        .attach(move || {
            scars::delay_until(*DEADLINE.get().unwrap());
            WAITER_REF.get().unwrap().send_events(EVENT);
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();
}
