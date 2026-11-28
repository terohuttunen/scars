//! An interrupt above an event handler's priority preempts the handler.
//! The handler raises the interrupt and spins for a bounded time; the
//! interrupt's handler records that it ran, and the event handler records
//! whether that happened inside its spin.
//!
//! The interrupt is one software can raise: on the E310x, whose PLIC has
//! no software pend, GPIO0 pin 0 driven high with its rising-edge
//! interrupt enabled; on the ESP32-C6, the `FROM_CPU_INTR0` source routed
//! to a CPU line; on the ESP32-S3, the `FROM_CPU_INTR0` source.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Events;
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicBool, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const EVENT_HANDLER_PRIORITY: Priority = Priority::interrupt(1);
const IRQ_PRIORITY: Priority = Priority::interrupt(2);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

/// How long the event handler waits for the interrupt to preempt it.
const SPIN: Duration = Duration::from_millis(50);

const TRIGGER: Events = 1 << 0;

static IRQ_RAN: AtomicBool = AtomicBool::new(false);
static PREEMPTED: AtomicBool = AtomicBool::new(false);
static EVENT_HANDLER_DONE: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "khal-esp32c6")]
mod irq {
    use scars::khal::{Esp32C6, pac};

    /// The CPU line `FROM_CPU_INTR0` is routed to, clear of the alarm's
    /// and the core-local interrupts' lines.
    pub const NUMBER: u16 = 9;

    fn from_cpu() -> &'static pac::intpri::CPU_INTR_FROM_CPU {
        // SAFETY: the test alone drives `FROM_CPU_INTR0`.
        unsafe { &*pac::INTPRI::PTR }.cpu_intr_from_cpu(0)
    }

    pub fn setup() {
        Esp32C6::map_source(pac::Interrupt::FROM_CPU_INTR0 as u16, NUMBER);
    }

    /// Assert the source; it stays asserted until acknowledged.
    pub fn raise() {
        from_cpu().write(|w| w.cpu_intr().set_bit());
    }

    pub fn acknowledge() {
        from_cpu().write(|w| w.cpu_intr().clear_bit());
    }
}

#[cfg(feature = "khal-esp32s3")]
mod irq {
    use scars::khal::pac;

    /// `FROM_CPU_INTR0`, a source software asserts. The khal routes it to
    /// the CPU line of its handler's priority.
    pub const NUMBER: u16 = pac::Interrupt::FROM_CPU_INTR0 as u16;

    fn from_cpu() -> &'static pac::system::CPU_INTR_FROM_CPU {
        // SAFETY: the test alone drives `FROM_CPU_INTR0`.
        unsafe { &*pac::SYSTEM::PTR }.cpu_intr_from_cpu(0)
    }

    pub fn setup() {}

    /// Assert the source; it stays asserted until acknowledged.
    pub fn raise() {
        from_cpu().write(|w| w.cpu_intr().set_bit());
    }

    pub fn acknowledge() {
        from_cpu().write(|w| w.cpu_intr().clear_bit());
    }
}

#[cfg(feature = "khal-e310x")]
mod irq {
    use scars::khal::pac::{GPIO0, Interrupt};

    pub const NUMBER: u16 = Interrupt::GPIO0 as u16;

    const PIN0: u32 = 1 << 0;

    fn gpio() -> &'static scars::khal::pac::gpio0::RegisterBlock {
        // SAFETY: the test alone drives GPIO0.
        unsafe { &*GPIO0::ptr() }
    }

    /// Pin 0 as an input and a low output, its rising-edge interrupt
    /// enabled and clear.
    pub fn setup() {
        let gpio = gpio();
        gpio.output_val.write(|w| unsafe { w.bits(0) });
        gpio.input_en.write(|w| unsafe { w.bits(PIN0) });
        gpio.output_en.write(|w| unsafe { w.bits(PIN0) });
        gpio.rise_ip.write(|w| unsafe { w.bits(PIN0) });
        gpio.rise_ie.write(|w| unsafe { w.bits(PIN0) });
    }

    /// Drive pin 0 high: its rising edge pends the interrupt.
    pub fn raise() {
        gpio().output_val.write(|w| unsafe { w.bits(PIN0) });
    }

    /// Clear the rising-edge latch, which holds the PLIC source pending.
    pub fn acknowledge() {
        gpio().rise_ip.write(|w| unsafe { w.bits(PIN0) });
    }
}

type IrqF = impl InterruptHandlerFn;
type EventHandlerF = impl EventHandlerFn;
type CheckerF = impl ThreadFn;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static EVENT_HANDLER: EventHandler<EVENT_HANDLER_PRIORITY, EventHandlerF> = EventHandler::new();
static CHECKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(IrqF, EventHandlerF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    irq::setup();
    IRQ_HANDLER
        .init(irq::NUMBER)
        .attach(|| {
            irq::acknowledge();
            IRQ_RAN.store(true, Ordering::SeqCst);
        })
        .enable();

    let event_handler = EVENT_HANDLER
        .init()
        .attach(|| {
            irq::raise();
            let deadline = Instant::now() + SPIN;
            while !IRQ_RAN.load(Ordering::SeqCst) && Instant::now() < deadline {
                core::hint::spin_loop();
            }
            PREEMPTED.store(IRQ_RAN.load(Ordering::SeqCst), Ordering::SeqCst);
            EVENT_HANDLER_DONE.store(true, Ordering::SeqCst);
        })
        .sender();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            event_handler.send_events(TRIGGER);
            while !EVENT_HANDLER_DONE.load(Ordering::SeqCst) {
                scars::delay(Duration::from_millis(10));
            }
            // The interrupt has run by now, inside the spin or after it.
            scars::delay(Duration::from_millis(10));
            assert!(IRQ_RAN.load(Ordering::SeqCst));
            assert!(PREEMPTED.load(Ordering::SeqCst));
            scars_test::test_succeed()
        })
        .start();
}
