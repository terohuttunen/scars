//! A delay whose deadline is near ends as promptly as a longer one: how
//! late a delay returns past its deadline does not depend on how near
//! the deadline was when the delay began. The thread alternates a
//! `NEAR` and a `FAR` delay and compares their average lateness.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};

const STACK_SIZE: usize = 1024;

const CHECKER_PRIORITY: Priority = Priority::thread(1);

/// Longer than the syscall takes to arm the alarm, so the deadline is
/// still ahead when it is armed.
const NEAR: Duration = Duration::from_micros(10);
const FAR: Duration = Duration::from_micros(110);
const ROUNDS: u64 = 200;
/// How much later than a far deadline a near one may return, on
/// average.
const MARGIN: Duration = Duration::from_micros(5);

type CheckerF = impl ThreadFn;

static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

/// How late past its deadline a delay of `duration` returns.
fn lateness(duration: Duration) -> Duration {
    let start = Instant::now();
    scars::delay(duration);
    start.elapsed().saturating_sub(duration)
}

#[scars::init]
#[define_opaque(CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            let mut near = Duration::ZERO;
            let mut far = Duration::ZERO;
            for _ in 0..ROUNDS {
                near = near + lateness(NEAR);
                far = far + lateness(FAR);
            }
            let near = near / ROUNDS;
            let far = far / ROUNDS;
            scars::printkln!(
                "average lateness: near {} us, far {} us",
                near.as_micros(),
                far.as_micros()
            );
            assert!(near <= far + MARGIN);
            scars_test::test_succeed()
        })
        .start();
}
