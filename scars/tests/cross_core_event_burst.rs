//! Event handlers on two cores send bursts of events to handlers on the
//! other core at the same time. Each cross-core send signals the target
//! core, and neither core can take the signal while its handler runs, so
//! both bursts must complete without the target taking it.
//!
//! Each burst handler marks itself running and waits for the other before
//! sending, so the two bursts overlap.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Events;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

const STACK_SIZE: usize = 2048;

const DRIVER_PRIORITY: Priority = Priority::thread(2);
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

const BURST: u32 = 16;
const GO: Events = 1 << 0;
const HIT: Events = 1 << 0;

static RUNNING: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
static SENT: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static RECEIVED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];

type DriverF = impl ThreadFn;
type Burst0F = impl EventHandlerFn;
type Burst1F = impl EventHandlerFn;
type Sink0F = impl EventHandlerFn;
type Sink1F = impl EventHandlerFn;

static DRIVER_STACK: Stack<STACK_SIZE> = Stack::new();
static DRIVER: Thread<DRIVER_PRIORITY, DriverF, { CoreId::DEFAULT }> = Thread::new("driver");
static BURST0: EventHandler<HANDLER_PRIORITY, Burst0F, { CoreId::new(0) }> = EventHandler::new();
static BURST1: EventHandler<HANDLER_PRIORITY, Burst1F, { CoreId::new(1) }> = EventHandler::new();
static SINK0: EventHandler<HANDLER_PRIORITY, Sink0F, { CoreId::new(0) }> = EventHandler::new();
static SINK1: EventHandler<HANDLER_PRIORITY, Sink1F, { CoreId::new(1) }> = EventHandler::new();

#[scars::init]
#[define_opaque(DriverF, Burst0F, Burst1F, Sink0F, Sink1F)]
fn init() {
    let sink0 = SINK0
        .init()
        .attach(|| RECEIVED[0].store(true, Ordering::SeqCst))
        .sender();
    let sink1 = SINK1
        .init()
        .attach(|| RECEIVED[1].store(true, Ordering::SeqCst))
        .sender();

    let burst0 = BURST0
        .init()
        .attach(move || {
            RUNNING[0].store(true, Ordering::SeqCst);
            while !RUNNING[1].load(Ordering::SeqCst) {
                core::hint::spin_loop();
            }
            for sent in 0..BURST {
                sink1.send_events(HIT);
                SENT[0].store(sent + 1, Ordering::SeqCst);
            }
        })
        .sender();
    let burst1 = BURST1
        .init()
        .attach(move || {
            RUNNING[1].store(true, Ordering::SeqCst);
            while !RUNNING[0].load(Ordering::SeqCst) {
                core::hint::spin_loop();
            }
            for sent in 0..BURST {
                sink0.send_events(HIT);
                SENT[1].store(sent + 1, Ordering::SeqCst);
            }
        })
        .sender();

    DRIVER
        .init(DRIVER_STACK.init())
        .attach(move || {
            burst1.send_events(GO);
            burst0.send_events(GO);
            for _ in 0..100 {
                if SENT[0].load(Ordering::SeqCst) == BURST
                    && SENT[1].load(Ordering::SeqCst) == BURST
                    && RECEIVED[0].load(Ordering::SeqCst)
                    && RECEIVED[1].load(Ordering::SeqCst)
                {
                    scars_test::test_succeed();
                }
                scars::delay(Duration::from_millis(10));
            }
            scars::printkln!(
                "sent {} and {}",
                SENT[0].load(Ordering::SeqCst),
                SENT[1].load(Ordering::SeqCst)
            );
            scars_test::test_fail()
        })
        .start();
}
