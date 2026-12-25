//! A CPU fault in an event handler that leaves the interrupt stack room
//! runs the kernel's fault path on that stack below the handler's frame:
//! a khal that checks its interrupt stack moves the stack pointer to the
//! stack's top after an overflow of the stack alone. A khal that checks
//! no interrupt stack skips the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::hint::black_box;
use core::sync::atomic::{AtomicUsize, Ordering};
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_khal::FaultContext;
use scars_test::stack;

const TRIGGER: scars::Events = 1;

type FaulterF = impl EventHandlerFn;
static FAULTER: EventHandler<{ Priority::interrupt(1) }, FaulterF> = EventHandler::new();

type SenderF = impl ThreadFn;
static SENDER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static SENDER: Thread<{ Priority::thread(1) }, SenderF> = Thread::new("sender");

/// The address of a local of the event handler, ahead of its fault.
static HANDLER_LOCAL: AtomicUsize = AtomicUsize::new(0);

/// Whether the khal checks its interrupt stack.
const CHECKED: bool = cfg!(any(
    feature = "khal-e310x",
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840",
    feature = "khal-rp2350"
));

/// An undefined instruction at the function's address.
#[cfg(target_arch = "arm")]
#[unsafe(naked)]
extern "C" fn undefined_instruction() -> ! {
    core::arch::naked_asm!("udf #0")
}

/// An undefined instruction at the function's address.
#[cfg(target_arch = "riscv32")]
#[unsafe(naked)]
extern "C" fn undefined_instruction() -> ! {
    core::arch::naked_asm!("unimp")
}

/// Fault in the event handler, with a local on its stack.
#[inline(never)]
fn fault_with_local() -> ! {
    let local = black_box(0u32);
    HANDLER_LOCAL.store(&raw const local as usize, Ordering::Relaxed);
    black_box(&local);
    #[cfg(any(target_arch = "arm", target_arch = "riscv32"))]
    undefined_instruction();
    #[cfg(not(any(target_arch = "arm", target_arch = "riscv32")))]
    scars_test::test_succeed()
}

#[scars::init]
#[define_opaque(FaulterF, SenderF)]
fn init() {
    if !CHECKED {
        scars::println!("the khal checks no interrupt stack");
        scars_test::test_succeed();
    }
    set_fault_hook(|report| {
        let FaultContext::EventHandler { .. } = report.kernel.context() else {
            scars::println!("a fault outside an event handler");
            scars_test::test_fail()
        };
        let local = black_box(0u32);
        let hook = &raw const local as usize;
        let handler = HANDLER_LOCAL.load(Ordering::Relaxed);
        if hook >= handler {
            scars::println!(
                "the fault hook's local at {:#x}, the handler's at {:#x}",
                hook,
                handler
            );
            scars_test::test_fail();
        }
        scars_test::test_succeed()
    });

    let sender = FAULTER.init().attach(|| fault_with_local()).sender();

    let _ = SENDER
        .init(SENDER_STACK.init())
        .attach(move || {
            sender.send_events(TRIGGER);
            scars::delay(Duration::from_millis(1000));
            scars::println!("the event handler did not fault");
            scars_test::test_fail()
        })
        .start();
}
