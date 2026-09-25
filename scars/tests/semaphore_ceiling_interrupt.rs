//! Deadlined waits on a thread-ceiling semaphore. A host pthread pends
//! IRQ0 repeatedly; the handler wakes a releaser thread at the ceiling,
//! which releases the units pended since its last run. Three threads
//! below the ceiling acquire under a short deadline, so timeouts race
//! the releases, and a fourth reads the count in long bursts at a
//! priority above theirs. Every unit is acquired.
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
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{CoreCeilingLock, OnceLock, Semaphore};
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::{Duration, Instant};
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(3);
const CEILING: Priority = Priority::thread(4);
const RELEASER_PRIORITY: Priority = Priority::thread(4);
const READER_PRIORITY: Priority = Priority::thread(3);
const WAITER_PRIORITY: Priority = Priority::thread(2);
const WATCHDOG_PRIORITY: Priority = Priority::thread(1);

const RELEASE: Events = 1 << 0;
const UNITS: u32 = 400;
const WAIT: Duration = Duration::from_micros(300);

static SEM: Semaphore<CoreCeilingLock<CEILING>> = Semaphore::new(0);
static ACQUIRED: AtomicU32 = AtomicU32::new(0);
/// Units pended and not yet released: pends before the releaser runs
/// coalesce into one run.
static PENDED: AtomicU32 = AtomicU32::new(0);
static RELEASER_THREAD: OnceLock<ThreadRef> = OnceLock::new();

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

type ReleaserF = impl ThreadFn;
static RELEASER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static RELEASER: Thread<RELEASER_PRIORITY, ReleaserF> = Thread::new("releaser");

type ReaderF = impl ThreadFn;
static READER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static READER: Thread<READER_PRIORITY, ReaderF> = Thread::new("reader");

type WaiterF = impl ThreadFn;
static WAITER_STACKS: [Stack<{ stack::SMALL }>; 3] = [const { Stack::new() }; 3];
static WAITERS: [Thread<WAITER_PRIORITY, WaiterF>; 3] = [
    Thread::new("waiter0"),
    Thread::new("waiter1"),
    Thread::new("waiter2"),
];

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
#[define_opaque(HandlerF, ReleaserF, ReaderF, WaiterF, WatchdogF)]
fn init() {
    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| RELEASER_THREAD.get().unwrap().send_events(RELEASE))
        .enable();

    let releaser = RELEASER.init(RELEASER_STACK.init()).attach(|| {
        let mut wait = WaitEvents::with_options(RELEASE, EventOptions::wait_any());
        loop {
            wait.wait();
            for _ in 0..PENDED.swap(0, Ordering::SeqCst) {
                SEM.release();
            }
        }
    });
    let _ = RELEASER_THREAD.set(releaser.get_ref());
    releaser.start();

    std::thread::Builder::new()
        .name("pender".into())
        .spawn(|| {
            std::thread::sleep(core::time::Duration::from_millis(20));
            for _ in 0..UNITS {
                PENDED.fetch_add(1, Ordering::SeqCst);
                pend_interrupt(Interrupt::IRQ0 as u16);
                std::thread::sleep(core::time::Duration::from_micros(500));
            }
        })
        .expect("pender thread spawn");

    for (thread, stack) in WAITERS.iter().zip(WAITER_STACKS.iter()) {
        thread.init(stack.init()).attach(acquire_units).start();
    }

    READER
        .init(READER_STACK.init())
        .attach(|| {
            loop {
                for _ in 0..2000 {
                    let _ = SEM.available();
                }
                scars::delay(Duration::from_micros(100));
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
