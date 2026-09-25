//! A delay inside an interrupt-lock section raises `BlockingForbidden`:
//! the switch away from the holder runs the next thread with interrupts
//! enabled while the section is open. Exercises the fault hook: the
//! expected fault ends the test successfully, and returning from the
//! delay fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::CoreInterruptLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const CORE: scars::CoreId = scars::CoreId::DEFAULT;
const SLEEPER_PRIORITY: Priority = Priority::thread(3);

type SleeperF = impl ThreadFn;
static SLEEPER_STACK: Stack<STACK_SIZE> = Stack::new();
static SLEEPER: Thread<SLEEPER_PRIORITY, SleeperF> = Thread::new("sleeper");

#[scars::init]
#[define_opaque(SleeperF)]
fn init() {
    set_fault_hook(|_| scars_test::test_succeed());

    SLEEPER
        .init(SLEEPER_STACK.init())
        .attach(|| {
            CoreInterruptLock::<CORE>::with(|_| {
                scars::delay(Duration::from_millis(2));
            });
            scars_test::test_fail()
        })
        .start();
}
