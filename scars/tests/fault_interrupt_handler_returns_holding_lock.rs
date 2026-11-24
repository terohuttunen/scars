//! An interrupt handler forgets the guard of a scoped ceiling lock and
//! returns with the lock held, which raises `LockHeldAtHandlerReturn`.
//! A host pthread pends IRQ0; the expected fault ends the test
//! successfully, and the watchdog's timeout fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

extern crate std;

use core::pin::Pin;
use scars::Stack;
use scars::fault::RuntimeError;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const HANDLER_PRIORITY: Priority = Priority::interrupt(1);
const CEILING: Priority = Priority::interrupt(2);

static LOCK: CeilingLock<CEILING> = CeilingLock::new();

type HandlerF = impl InterruptHandlerFn;
static HANDLER: InterruptHandler<HANDLER_PRIORITY, HandlerF> = InterruptHandler::new();

type WatchdogF = impl ThreadFn;
static WATCHDOG_STACK: Stack<{ stack::SMALL }> = Stack::new();
static WATCHDOG: Thread<{ Priority::thread(1) }, WatchdogF> = Thread::new("watchdog");

#[scars::init]
#[define_opaque(HandlerF, WatchdogF)]
fn init() {
    set_fault_hook(|info| {
        scars_test::expect_fault(info, RuntimeError::LOCK_HELD_AT_HANDLER_RETURN)
    });

    HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| core::mem::forget(Pin::static_ref(&LOCK).lock()))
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
