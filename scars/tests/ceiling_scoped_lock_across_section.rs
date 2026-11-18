//! A scoped ceiling lock that crosses the boundary of a ceiling section:
//! taken inside the section and held past its end, then taken before a
//! section and released inside it. Once the section ends, the interrupt
//! threshold is the ceiling the thread still holds: the lock's while
//! its guard lives, none after.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::pin::Pin;
use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::khal::HAL;
use scars::prelude::*;
use scars::sync::CeilingLock;
use scars::thread::{Thread, ThreadFn};
use scars_khal::InterruptController;
use scars_test::stack;

const LEVEL: u8 = 1;
const CEILING: Priority = Priority::interrupt(LEVEL);

static LOCK: CeilingLock<CEILING> = CeilingLock::new();

type RunnerF = impl ThreadFn;

static RUNNER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static RUNNER: Thread<{ Priority::thread(1) }, RunnerF> = Thread::new("runner");

/// The calling core's interrupt threshold.
fn threshold() -> Option<u8> {
    <HAL as InterruptController>::get_interrupt_threshold()
}

#[scars::init]
#[define_opaque(RunnerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let guard = CeilingLock::<CEILING>::with(|_| Pin::static_ref(&LOCK).lock());
            assert_eq!(threshold(), Some(LEVEL), "a lock held past the section");
            drop(guard);
            assert_eq!(threshold(), None, "the lock's release");

            let guard = Pin::static_ref(&LOCK).lock();
            CeilingLock::<CEILING>::with(move |_| drop(guard));
            assert_eq!(threshold(), None, "a lock released inside the section");

            scars_test::test_succeed()
        })
        .start();
}
