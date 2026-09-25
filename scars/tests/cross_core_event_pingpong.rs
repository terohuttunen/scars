//! Threads on two cores exchange events in lockstep: each waits for the
//! other's event before sending its own, so every send crosses cores
//! and a lost cross-core wake stops the exchange.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::prelude::*;
use scars::sync::OnceLock;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::Duration;
use scars::{EventOptions, Events, WaitEvents};
use scars_test::stack;

const PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(3);

const ROUNDS: u32 = 10_000;
const PING: Events = 1 << 0;
const PONG: Events = 1 << 1;
const GO: Events = 1 << 2;

static PINGER_REF: OnceLock<ThreadRef> = OnceLock::new();
static PONGER_REF: OnceLock<ThreadRef> = OnceLock::new();
static ROUNDS_DONE: AtomicU32 = AtomicU32::new(0);

type PingerF = impl ThreadFn;
type PongerF = impl ThreadFn;
type WatchdogF = impl ThreadFn;

static PINGER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static PINGER: Thread<PRIORITY, PingerF, { CoreId::DEFAULT }> = Thread::new("pinger");
static PONGER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static PONGER: Thread<PRIORITY, PongerF, { CoreId::new(1) }> = Thread::new("ponger");
static WATCHDOG_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF, { CoreId::DEFAULT }> =
    Thread::new("watchdog");

fn wait_for(events: Events) {
    let mut wait = WaitEvents::with_options(events, EventOptions::wait_any());
    wait.wait();
}

#[scars::init]
#[define_opaque(PingerF, PongerF, WatchdogF)]
fn init() {
    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_secs(20));
            scars::printkln!("rounds done: {}", ROUNDS_DONE.load(Ordering::SeqCst));
            scars_test::test_fail()
        })
        .start();

    let pinger = PINGER
        .init(PINGER_STACK.init())
        .attach(|| {
            // SAFETY: `current` states no contract; this is thread
            // context.
            let _ = PINGER_REF.set(unsafe { ThreadRef::current() });
            wait_for(GO);
            let ponger = PONGER_REF.get().unwrap();
            for round in 0..ROUNDS {
                ponger.send_events(PING);
                wait_for(PONG);
                ROUNDS_DONE.store(round + 1, Ordering::SeqCst);
            }
            scars_test::test_succeed()
        })
        .start();

    // Started last: `init` returns and core 0 idles while core 1
    // processes the start.
    let ponger = PONGER
        .init(PONGER_STACK.init())
        .attach(|| {
            loop {
                wait_for(PING);
                PINGER_REF.get().unwrap().send_events(PONG);
            }
        })
        .start();
    let _ = PONGER_REF.set(ponger);
    pinger.send_events(GO);
}
