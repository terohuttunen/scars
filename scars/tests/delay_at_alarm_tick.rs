//! A delay ends whatever tick its deadline falls on relative to the
//! arming of the alarm: the delayer runs every span from zero to
//! `SPAN` ticks `ROUNDS` times, so some deadline lands on the tick the
//! khal arms the alarm in. A lost alarm stalls every kernel timer, so
//! the watchdog below the delayer reads the clock alone.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const DELAYER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

/// Delays of 0 to `SPAN - 1` ticks.
const SPAN: u32 = 64;
const ROUNDS: u32 = 300;
/// How long a delay may take to return before the watchdog fails the
/// test.
const STALL: Duration = Duration::from_millis(500);

/// Delays completed by the delayer.
static COMPLETED: AtomicU32 = AtomicU32::new(0);
/// The span of the delay in progress, in ticks.
static SPAN_TICKS: AtomicU32 = AtomicU32::new(0);

type DelayerF = impl ThreadFn;
type WatchdogF = impl ThreadFn;

static DELAYER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static DELAYER: Thread<DELAYER_PRIORITY, DelayerF> = Thread::new("delayer");
static WATCHDOG_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[scars::init]
#[define_opaque(DelayerF, WatchdogF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    DELAYER
        .init(DELAYER_STACK.init())
        .attach(|| {
            for _ in 0..ROUNDS {
                for span in 0..SPAN {
                    SPAN_TICKS.store(span, Ordering::Relaxed);
                    scars::delay(Duration::from_ticks(span as u64));
                    COMPLETED.fetch_add(1, Ordering::Relaxed);
                }
            }
            scars_test::test_succeed()
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            let mut seen = COMPLETED.load(Ordering::Relaxed);
            let mut since = Instant::now();
            loop {
                let completed = COMPLETED.load(Ordering::Relaxed);
                if completed != seen {
                    seen = completed;
                    since = Instant::now();
                } else if since.elapsed() > STALL {
                    scars::printkln!(
                        "a delay of {} ticks did not return, after {} delays",
                        SPAN_TICKS.load(Ordering::Relaxed),
                        completed
                    );
                    scars_test::test_fail()
                }
            }
        })
        .start();
}
