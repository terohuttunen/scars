//! The calls that do not block run inside a thread-ceiling section: a
//! channel's `try_send` and `try_recv`, and `WaitEvents::try_wait`,
//! return there.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::WaitEvents;
use scars::prelude::*;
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
    static CHANNEL: CeilingChannel<u8, 1, CEILING> = CeilingChannel::new();
    let (tx, rx) = CHANNEL.split();

    THREAD
        .init(STACK.init())
        .attach(move || {
            CeilingLock::<CEILING>::with(|_| {
                assert!(tx.try_send(7).is_ok());
                assert!(matches!(rx.try_recv(), Ok(7)));
                let _ = WaitEvents::with_events(1).try_wait();
            });
            scars_test::test_succeed()
        })
        .start();
}
