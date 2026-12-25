//! An interrupt that preempts a handler whose stack pointer lies less
//! than the trap vector's 80-byte nested frame above the ISR stack's PMP
//! guard faults with an access to the guard. The fault hook reports it
//! from the handler's context, with memory outside the ISR stack as the
//! handler left it: a canary, whose address the preempted handler holds
//! in t6, keeps its pattern.
//!
//! The event handler moves `sp` to 80 bytes above `_isr_stack_start`,
//! the guard's 32 bytes and 48 above them, where the nested frame starts
//! at the guard's low end. It loads the canary's address into t6 and
//! raises GPIO0 pin 0's rising-edge interrupt, above its own priority,
//! which preempts it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::Stack;
use scars::events::{EventHandler, EventHandlerFn};
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::pac::{GPIO0, Interrupt};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_khal::FaultContext;
use scars_test::stack;

const TRIGGER: scars::Events = 1;

/// Bytes of the ISR stack's PMP guard, from `_isr_stack_start` up.
const GUARD: usize = 32;

/// Bytes of the trap vector's nested frame; `sp` at that many bytes
/// above `_isr_stack_start` places the frame at the guard's low end.
const NESTED_FRAME: usize = 80;

/// GPIO0 pin 0.
const PIN0: u32 = 1 << 0;

/// Iterations the event handler waits for the interrupt.
const SPINS: u32 = 1_000_000;

const PATTERN: u32 = 0xa5a5_5a5a;

/// Words of the canary: a thread context's 32 words, as many as the
/// trap vector saves at a thread context's address.
const CANARY_WORDS: usize = 32;

static CANARY: [AtomicU32; CANARY_WORDS] = [const { AtomicU32::new(PATTERN) }; CANARY_WORDS];

/// Whether the interrupt's handler ran.
static IRQ_RAN: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    static _isr_stack_start: u8;
}

type IrqF = impl InterruptHandlerFn;
static IRQ_HANDLER: InterruptHandler<{ Priority::interrupt(2) }, IrqF> = InterruptHandler::new();

type PreemptedF = impl EventHandlerFn;
static PREEMPTED: EventHandler<{ Priority::interrupt(1) }, PreemptedF> = EventHandler::new();

type SenderF = impl ThreadFn;
static SENDER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static SENDER: Thread<{ Priority::thread(1) }, SenderF> = Thread::new("sender");

fn gpio() -> &'static scars::khal::pac::gpio0::RegisterBlock {
    // SAFETY: the test alone drives GPIO0.
    unsafe { &*GPIO0::ptr() }
}

/// Run with `sp` at `sp` and t6 at `t6`, store `value` to `register`,
/// and count `spins` down; restore `sp` and return. The loop touches no
/// memory.
#[unsafe(naked)]
extern "C" fn raise_with_sp(sp: usize, t6: usize, register: usize, value: u32, spins: u32) {
    core::arch::naked_asm!(
        "mv t0, sp",
        "mv sp, a0",
        "mv t6, a1",
        "sw a3, 0(a2)",
        "1:",
        "addi a4, a4, -1",
        "bnez a4, 1b",
        "mv sp, t0",
        "ret",
    )
}

#[scars::init]
#[define_opaque(IrqF, PreemptedF, SenderF)]
fn init() {
    set_fault_hook(|report| {
        let Some(fault) = report.hardware else {
            scars::println!("a fault without a hardware exception");
            scars_test::test_fail()
        };
        scars::println!(
            "fault: mcause {}, mepc {:#x}, mtval {:#x}",
            fault.code,
            fault.mepc,
            fault.mtval
        );
        let mut intact = true;
        for (index, word) in CANARY.iter().enumerate() {
            let value = word.load(Ordering::Relaxed);
            if value != PATTERN {
                scars::println!("canary word {} at {:#x}", index, value);
                intact = false;
            }
        }
        if !intact {
            scars::println!("the trap vector wrote the canary");
            scars_test::test_fail();
        }
        let FaultContext::EventHandler { .. } = report.kernel.context() else {
            scars::println!("a fault outside the event handler");
            scars_test::test_fail()
        };
        let low = &raw const _isr_stack_start as usize;
        if !(matches!(fault.code, 5 | 7) && (low..low + GUARD).contains(&fault.mtval)) {
            scars::println!("a fault other than an access to the guard");
            scars_test::test_fail();
        }
        scars_test::test_succeed()
    });

    // Pin 0 as an input and a low output, its rising-edge interrupt
    // enabled and clear.
    let pins = gpio();
    pins.output_val.write(|w| unsafe { w.bits(0) });
    pins.input_en.write(|w| unsafe { w.bits(PIN0) });
    pins.output_en.write(|w| unsafe { w.bits(PIN0) });
    pins.rise_ip.write(|w| unsafe { w.bits(PIN0) });
    pins.rise_ie.write(|w| unsafe { w.bits(PIN0) });

    IRQ_HANDLER
        .init(Interrupt::GPIO0 as u16)
        .attach(|| {
            gpio().rise_ip.write(|w| unsafe { w.bits(PIN0) });
            IRQ_RAN.store(true, Ordering::Relaxed);
        })
        .enable();

    let sender = PREEMPTED
        .init()
        .attach(|| {
            let low = &raw const _isr_stack_start as usize;
            raise_with_sp(
                low + NESTED_FRAME,
                CANARY.as_ptr() as usize,
                gpio().output_val.as_ptr() as usize,
                PIN0,
                SPINS,
            );
            if IRQ_RAN.load(Ordering::Relaxed) {
                scars::println!("the interrupt returned without a fault");
            } else {
                scars::println!("the interrupt did not preempt the event handler");
            }
            scars_test::test_fail()
        })
        .sender();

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
