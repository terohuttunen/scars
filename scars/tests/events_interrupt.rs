//! Deadlined event waits against an interrupt-context sender. A host
//! pthread pends IRQ0 repeatedly; the handler sends `PENDED` to two
//! threads. One waits for it alone, the other for it together with
//! `TICK`, which a third thread sends on a short period; both wait
//! under a short deadline, so timeouts race the sends. The send that
//! follows the last pend reaches the first thread.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use scars::Stack;
use scars::events::{EventOptions, Events, WaitEvents};
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::OnceLock;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::{Duration, Instant};
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(3);
const ANY_PRIORITY: Priority = Priority::thread(4);
const TICKER_PRIORITY: Priority = Priority::thread(3);
const ALL_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

const PENDED: Events = 1 << 0;
const TICK: Events = 1 << 1;
const SENDS: u32 = 400;
const WAIT: Duration = Duration::from_micros(300);

/// Pends the handler has sent for. Pends before the handler runs
/// coalesce into one run.
static SENT: AtomicU32 = AtomicU32::new(0);
static PENDED_COUNT: AtomicU32 = AtomicU32::new(0);
static ANY_THREAD: OnceLock<ThreadRef> = OnceLock::new();
static ALL_THREAD: OnceLock<ThreadRef> = OnceLock::new();

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

type AnyF = impl ThreadFn;
static ANY_STACK: Stack<{ stack::SMALL }> = Stack::new();
static ANY: Thread<ANY_PRIORITY, AnyF> = Thread::new("any");

type TickerF = impl ThreadFn;
static TICKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static TICKER: Thread<TICKER_PRIORITY, TickerF> = Thread::new("ticker");

type AllF = impl ThreadFn;
static ALL_STACK: Stack<{ stack::SMALL }> = Stack::new();
static ALL: Thread<ALL_PRIORITY, AllF> = Thread::new("all");

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<WATCHDOG_PRIORITY, WatchdogF> = Thread::new("watchdog");

#[scars::init]
#[define_opaque(HandlerF, AnyF, TickerF, AllF, WatchdogF)]
fn init() {
    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| {
            SENT.fetch_add(PENDED_COUNT.swap(0, Ordering::SeqCst), Ordering::SeqCst);
            ANY_THREAD.get().unwrap().send_events(PENDED);
            ALL_THREAD.get().unwrap().send_events(PENDED);
        })
        .enable();

    let any = ANY.init(ANY_STACK.init()).attach(|| {
        let mut wait = WaitEvents::with_options(PENDED, EventOptions::wait_any());
        loop {
            if wait.wait_until(Instant::now() + WAIT).is_ok()
                && SENT.load(Ordering::SeqCst) == SENDS
            {
                scars_test::test_succeed();
            }
        }
    });
    let _ = ANY_THREAD.set(any.get_ref());

    let all = ALL.init(ALL_STACK.init()).attach(|| {
        let mut wait = WaitEvents::with_events(PENDED | TICK);
        loop {
            let _ = wait.wait_until(Instant::now() + WAIT);
        }
    });
    let _ = ALL_THREAD.set(all.get_ref());

    std::thread::Builder::new()
        .name("sender".into())
        .spawn(|| {
            std::thread::sleep(core::time::Duration::from_millis(20));
            for _ in 0..SENDS {
                PENDED_COUNT.fetch_add(1, Ordering::SeqCst);
                pend_interrupt(Interrupt::IRQ0 as u16);
                std::thread::sleep(core::time::Duration::from_micros(500));
            }
        })
        .expect("sender thread spawn");

    any.start();
    all.start();

    TICKER
        .init(TICKER_STACK.init())
        .attach(|| {
            loop {
                scars::delay(Duration::from_micros(150));
                ALL_THREAD.get().unwrap().send_events(TICK);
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
