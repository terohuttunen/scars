//! Deadlined semaphore waits against an interrupt-context releaser. A
//! host pthread pends IRQ0 repeatedly; the handler releases the units
//! pended since its last run. Three threads acquire under a short
//! deadline, so timeouts race the releases, and a fourth switches in
//! and out on a short period. Every unit is acquired.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{CoreInterruptLock, Semaphore};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(3);
const HIGH_PRIORITY: Priority = Priority::thread(4);
const TICKER_PRIORITY: Priority = Priority::thread(3);
const MID_PRIORITY: Priority = Priority::thread(2);
const LOW_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

const UNITS: u32 = 400;
const WAIT: Duration = Duration::from_micros(300);

static SEM: Semaphore<CoreInterruptLock> = Semaphore::new(0);
static ACQUIRED: AtomicU32 = AtomicU32::new(0);
/// Units pended and not yet released: pends before the handler runs
/// coalesce into one run.
static PENDED: AtomicU32 = AtomicU32::new(0);

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

type HighF = impl ThreadFn;
static HIGH_STACK: Stack<{ stack::SMALL }> = Stack::new();
static HIGH: Thread<HIGH_PRIORITY, HighF> = Thread::new("high");

type TickerF = impl ThreadFn;
static TICKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static TICKER: Thread<TICKER_PRIORITY, TickerF> = Thread::new("ticker");

type MidF = impl ThreadFn;
static MID_STACK: Stack<{ stack::SMALL }> = Stack::new();
static MID: Thread<MID_PRIORITY, MidF> = Thread::new("mid");

type LowF = impl ThreadFn;
static LOW_STACK: Stack<{ stack::SMALL }> = Stack::new();
static LOW: Thread<LOW_PRIORITY, LowF> = Thread::new("low");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

/// Acquires units under `WAIT` until the last one, which ends the test.
fn acquire_units() -> ! {
    loop {
        if SEM.acquire_until(Instant::now() + WAIT).is_ok()
            && ACQUIRED.fetch_add(1, Ordering::SeqCst) + 1 == UNITS
        {
            assert_eq!(SEM.available(), 0);
            scars_test::test_succeed();
        }
    }
}

#[scars::init]
#[define_opaque(HandlerF, HighF, TickerF, MidF, LowF, WatchdogF)]
fn init() {
    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| {
            for _ in 0..PENDED.swap(0, Ordering::SeqCst) {
                SEM.release();
            }
        })
        .enable();

    std::thread::Builder::new()
        .name("releaser".into())
        .spawn(|| {
            std::thread::sleep(core::time::Duration::from_millis(20));
            for _ in 0..UNITS {
                PENDED.fetch_add(1, Ordering::SeqCst);
                pend_interrupt(Interrupt::IRQ0 as u16);
                std::thread::sleep(core::time::Duration::from_micros(500));
            }
        })
        .expect("releaser thread spawn");

    HIGH.init(HIGH_STACK.init()).attach(acquire_units).start();
    MID.init(MID_STACK.init()).attach(acquire_units).start();
    LOW.init(LOW_STACK.init()).attach(acquire_units).start();

    TICKER
        .init(TICKER_STACK.init())
        .attach(|| {
            loop {
                scars::delay(Duration::from_micros(150));
            }
        })
        .start();

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_secs(5));
            scars_test::test_fail()
        })
        .start();
}
