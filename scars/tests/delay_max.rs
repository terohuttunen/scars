//! `delay(Duration::MAX)` holds the thread for the rest of the clock's
//! range: the deadline saturates at the last representable instant.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const SLEEPER_PRIORITY: Priority = Priority::thread(2);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

type SleeperF = impl ThreadFn;
static SLEEPER_STACK: Stack<STACK_SIZE> = Stack::new();
static SLEEPER: Thread<SLEEPER_PRIORITY, SleeperF> = Thread::new("sleeper");

type CheckerF = impl ThreadFn;
static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(SleeperF, CheckerF)]
fn init() {
    SLEEPER
        .init(SLEEPER_STACK.init())
        .attach(|| {
            scars::delay(Duration::MAX);
            panic!("delay(Duration::MAX) returned");
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(50));
            scars_test::test_succeed();
        })
        .start();
}
