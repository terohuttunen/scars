//! An event handler that releases a scoped ceiling lock keeps running
//! at its own priority. An interrupt below the handler's priority,
//! pended after the release, runs once the handler returns, not inside
//! it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::pin::Pin;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::sync::CoreCeilingLock;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};

const STACK_SIZE: usize = 16384;

const EVENT_HANDLER_PRIORITY: Priority = Priority::interrupt(3);
const IRQ_PRIORITY: Priority = Priority::interrupt(2);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

const TRIGGER: scars::Events = 1;

static LOCK: CoreCeilingLock<EVENT_HANDLER_PRIORITY> = CoreCeilingLock::new();
static IRQ_RAN: AtomicBool = AtomicBool::new(false);
static PREEMPTED: AtomicBool = AtomicBool::new(false);
static HANDLED: AtomicBool = AtomicBool::new(false);

type EventF = impl EventHandlerFn;
type IrqF = impl InterruptHandlerFn;
type CheckerF = impl ThreadFn;

static EVENT_HANDLER: EventHandler<EVENT_HANDLER_PRIORITY, EventF> = EventHandler::new();
static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(EventF, IrqF, CheckerF)]
fn init() {
    IRQ_HANDLER
        .init(Interrupt::IRQ0 as u16)
        .attach(|| IRQ_RAN.store(true, Ordering::SeqCst))
        .enable();

    let sender = EVENT_HANDLER
        .init()
        .attach(|| {
            drop(Pin::static_ref(&LOCK).lock());
            pend_interrupt(Interrupt::IRQ0 as u16);
            let until = Instant::now() + Duration::from_millis(2);
            while Instant::now() < until {}
            PREEMPTED.store(IRQ_RAN.load(Ordering::SeqCst), Ordering::SeqCst);
            HANDLED.store(true, Ordering::SeqCst);
        })
        .sender();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            sender.send_events(TRIGGER);
            scars::delay(Duration::from_millis(50));
            assert!(HANDLED.load(Ordering::SeqCst));
            assert!(IRQ_RAN.load(Ordering::SeqCst));
            assert!(!PREEMPTED.load(Ordering::SeqCst));
            scars_test::test_succeed()
        })
        .start();
}
