//! A `recv` inside a thread-ceiling section raises `BlockedUnderLock`
//! with an item waiting, which the call would return without blocking:
//! a call that may block checks its caller on entry. Exercises the
//! fault hook: the expected fault ends the test successfully, and
//! returning from `recv` fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::{CeilingChannel, CeilingLock};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const THREAD_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = Priority::thread(5);

type ThreadF = impl ThreadFn;

static STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");

#[scars::init]
#[define_opaque(ThreadF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BLOCKED_UNDER_LOCK));

    static CHANNEL: CeilingChannel<u8, 1, CEILING> = CeilingChannel::new();
    let (tx, rx) = CHANNEL.split();

    THREAD
        .init(STACK.init())
        .attach(move || {
            tx.send(1);
            CeilingLock::<CEILING>::with(|_| {
                let _ = rx.recv();
            });
            scars_test::test_fail()
        })
        .start();
}
