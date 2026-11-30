//! With `track-locks`, the fault report names the call into a channel
//! that raised the fault: the channel's halves call through a trait
//! object.
//!
//! A host pthread pends IRQ0. Its handler, at the channel's ceiling,
//! receives from the channel, a call that may block, which raises
//! `NotInThread` on entry, before the channel's section opens. The fault
//! hook checks that the fault's location is the line of the `recv` call
//! in this file and that the handler holds no lock; the watchdog's
//! timeout fails the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use scars::Stack;
use scars::fault::RuntimeError;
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
        scars::println!("fault report: {}", what);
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
        match report.location {
            Some(location) => {
                check(location.file() == file!(), "file");
                check(location.line() == LINE.load(Ordering::SeqCst), "line");
            }
            None => check(false, "location"),
        }
        let mut count = 0;
        report.kernel.held_locks(&mut |_| count += 1);
        check(count == 0, "lock count");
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
