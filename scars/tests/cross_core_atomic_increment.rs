//! An atomic read-modify-write is atomic across cores: a counter both
//! cores increment with `fetch_add`, with no lock, loses no increment.
//! Each core's thread publishes its completion with a plain store.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const PRIORITY: Priority = Priority::thread(2);
const ROUNDS: u32 = 1_000_000;

static COUNTER: AtomicU32 = AtomicU32::new(0);
static CORE1_DONE: AtomicBool = AtomicBool::new(false);

type Core0F = impl ThreadFn;
type Core1F = impl ThreadFn;

static STACK0: Stack<{ stack::SMALL }> = Stack::new();
static CORE0: Thread<PRIORITY, Core0F, { CoreId::DEFAULT }> = Thread::new("core0");
static STACK1: Stack<{ stack::SMALL }> = Stack::new();
static CORE1: Thread<PRIORITY, Core1F, { CoreId::new(1) }> = Thread::new("core1");

#[scars::init]
#[define_opaque(Core0F, Core1F)]
fn init() {
    CORE1
        .init(STACK1.init())
        .attach(|| {
            for _ in 0..ROUNDS {
                COUNTER.fetch_add(1, Ordering::Relaxed);
            }
            CORE1_DONE.store(true, Ordering::Release);
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();

    CORE0
        .init(STACK0.init())
        .attach(|| {
            for _ in 0..ROUNDS {
                COUNTER.fetch_add(1, Ordering::Relaxed);
            }
            // Acquire pairs with core 1's `Release` store: its increments
            // are visible once the flag reads set.
            while !CORE1_DONE.load(Ordering::Acquire) {
                scars::delay(Duration::from_millis(1));
            }
            let total = COUNTER.load(Ordering::Relaxed);
            scars::printkln!("counter {} of {}", total, 2 * ROUNDS);
            assert_eq!(total, 2 * ROUNDS);
            scars_test::test_succeed()
        })
        .start();
}
