//! With `track-locks`, the fault report names the call into a channel
//! that took the lock the faulting interrupt handler holds: the channel's
//! halves call through a trait object.
//!
//! A host pthread pends IRQ0. Its handler, at the channel's ceiling,
//! receives from the empty channel, whose wait raises `NotInThread` inside
//! the channel's nesting ceiling section. The fault hook checks that the
//! report lists that section at the line of the `recv` call in this file;
//! the watchdog's timeout fails the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use scars::Stack;
use scars::fault::{LockKind, PriorityInfo, RuntimeError};
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::channel::CeilingChannel;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const CEILING: Priority = Priority::interrupt(1);

static CHANNEL: CeilingChannel<u32, 1, CEILING> = CeilingChannel::new();

/// The line of the `recv` call.
static LINE: AtomicU32 = AtomicU32::new(0);

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<CEILING, HandlerF> = InterruptHandler::new();

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<{ Priority::thread(1) }, WatchdogF> = Thread::new("watchdog");

fn check(condition: bool, what: &str) {
    if !condition {
        scars::println!("held locks: {}", what);
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(HandlerF, WatchdogF)]
fn init() {
    set_fault_hook(|report| {
        if report.error.code() != RuntimeError::NOT_IN_THREAD {
            scars_test::expect_fault(report, RuntimeError::NOT_IN_THREAD)
        }
        let mut count = 0;
        report.kernel.held_locks(&mut |lock| {
            check(count == 0, "extra lock");
            check(lock.kind == LockKind::Nesting, "kind");
            check(lock.ceiling == Some(PriorityInfo::Interrupt(1)), "ceiling");
            match lock.location {
                Some(location) => {
                    check(location.file() == file!(), "file");
                    check(location.line() == LINE.load(Ordering::SeqCst), "line");
                }
                None => check(false, "location"),
            }
            count += 1;
        });
        check(count == 1, "lock count");
        scars_test::test_succeed()
    });

    let (_sender, receiver) = CHANNEL.split();
    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(move || {
            LINE.store(line!() + 1, Ordering::SeqCst);
            receiver.recv();
        })
        .enable();

    std::thread::Builder::new()
        .name("pender".into())
        .spawn(|| {
            std::thread::sleep(core::time::Duration::from_millis(20));
            pend_interrupt(Interrupt::IRQ0 as u16);
        })
        .expect("pender thread spawn");

    WATCHDOG
        .init(WATCHDOG_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(2000));
            scars_test::test_fail()
        })
        .start();
}
