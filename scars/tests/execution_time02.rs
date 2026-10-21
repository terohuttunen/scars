#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::{Duration, Instant};
use scars_test::stack;

const TICKER_PRIORITY: Priority = Priority::thread(10);
const PROBER_PRIORITY: Priority = Priority::thread(5);
const WATCHDOG_PRIORITY: Priority = Priority::thread(2);

/// Period of the ticker's wakeups: every expiry preempts the prober with
/// an alarm interrupt, a service call and two thread switches. Longer than
/// a delay's round trip on every board, which reaches 1.5 ms on the 8 MHz
/// STM32F0 with `execution-time-monitor`: at a shorter period the ticker
/// stays ready and the prober never runs.
const TICK: Duration = Duration::from_millis(2);
/// Wall time the prober samples its clock.
const RUN: Duration = Duration::from_millis(500);

type TickerF = impl ThreadFn;
type ProberF = impl ThreadFn;
type WatchdogF = impl ThreadFn;

static TICKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static TICKER: Thread<TICKER_PRIORITY, TickerF> = Thread::new("ticker");
static PROBER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static PROBER: Thread<PROBER_PRIORITY, ProberF> = Thread::new("prober");
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

/// The running thread's CPU clock is monotonic under interrupt load.
///
/// The prober reads its own `execution_time` in a tight loop while a
/// higher-priority ticker preempts it every `TICK`. Each preemption charges
/// the prober's run-slice at the interrupt boundary; a read that straddles
/// the boundary must not combine the pre-charge accumulator with the
/// post-charge origin, which reads as the clock running backwards by the
/// slice.
#[scars::init]
#[define_opaque(TickerF, ProberF, WatchdogF)]
fn init() {
    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(move || {
            scars::delay(Duration::from_millis(3000));
            scars_test::test_fail()
        })
        .start();

    TICKER
        .init(TICKER_STACK.init())
        .attach(move || {
            loop {
                scars::delay(TICK);
            }
        })
        .start();

    PROBER
        .init(PROBER_STACK.init())
        .attach(move || {
            let me = unsafe { ThreadRef::current() };
            let t0 = Instant::now();
            let mut previous = me.execution_time();
            let mut samples: u32 = 0;
            let mut backwards: u32 = 0;
            while t0.elapsed() < RUN {
                let now = me.execution_time();
                if now < previous {
                    backwards += 1;
                }
                previous = now;
                samples += 1;
            }
            scars::printkln!("samples={} backwards={}", samples, backwards);
            assert!(samples > 1000);
            assert_eq!(backwards, 0);
            scars_test::test_succeed()
        })
        .start();
}
