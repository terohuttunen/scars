//! Claiming an interrupt masks every interrupt at or below its priority
//! before its handler can be preempted, on the ESP32-C6. The thread
//! raises a `LOW` and a `HIGH` interrupt together; the core takes
//! `HIGH` first, and `LOW`, pending since before the claim, must wait
//! for `HIGH` to finish. `LOW`'s handler counts the runs it made inside
//! `HIGH`'s.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::kernel::exception::set_fault_hook;
use scars::khal::{Esp32C6, pac};
use scars::prelude::*;
use scars::sync::InterruptLock;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

const HIGH_PRIORITY: Priority = Priority::interrupt(5);
const LOW_PRIORITY: Priority = Priority::interrupt(1);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

/// CPU lines of the two `FROM_CPU` sources, clear of the alarm's and
/// the core-local interrupts' lines.
const HIGH_LINE: u16 = 9;
const LOW_LINE: u16 = 10;
const ROUNDS: u32 = 10_000;

static IN_HIGH: AtomicBool = AtomicBool::new(false);
static LOW_RUNS: AtomicU32 = AtomicU32::new(0);
static LOW_INSIDE_HIGH: AtomicU32 = AtomicU32::new(0);

fn from_cpu(n: usize) -> &'static pac::intpri::CPU_INTR_FROM_CPU {
    // SAFETY: the test alone drives `FROM_CPU_INTR0` and `FROM_CPU_INTR1`.
    unsafe { &*pac::INTPRI::PTR }.cpu_intr_from_cpu(n)
}

type HighF = impl InterruptHandlerFn;
type LowF = impl InterruptHandlerFn;
type CheckerF = impl ThreadFn;

static HIGH: InterruptHandler<HIGH_PRIORITY, HighF> = InterruptHandler::new();
static LOW: InterruptHandler<LOW_PRIORITY, LowF> = InterruptHandler::new();
static CHECKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(HighF, LowF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    Esp32C6::map_source(pac::Interrupt::FROM_CPU_INTR0 as u16, HIGH_LINE);
    Esp32C6::map_source(pac::Interrupt::FROM_CPU_INTR1 as u16, LOW_LINE);

    HIGH.init(HIGH_LINE)
        .attach(|| {
            IN_HIGH.store(true, Ordering::SeqCst);
            from_cpu(0).write(|w| w.cpu_intr().clear_bit());
            for i in 0..50u32 {
                core::hint::black_box(i);
            }
            IN_HIGH.store(false, Ordering::SeqCst);
        })
        .enable();

    LOW.init(LOW_LINE)
        .attach(|| {
            if IN_HIGH.load(Ordering::SeqCst) {
                LOW_INSIDE_HIGH.fetch_add(1, Ordering::SeqCst);
            }
            from_cpu(1).write(|w| w.cpu_intr().clear_bit());
            LOW_RUNS.fetch_add(1, Ordering::SeqCst);
        })
        .enable();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            for round in 1..=ROUNDS {
                InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
                    from_cpu(1).write(|w| w.cpu_intr().set_bit());
                    from_cpu(0).write(|w| w.cpu_intr().set_bit());
                });
                while LOW_RUNS.load(Ordering::SeqCst) < round {}
            }
            scars::printkln!(
                "low ran inside high {} of {} times",
                LOW_INSIDE_HIGH.load(Ordering::SeqCst),
                ROUNDS
            );
            assert_eq!(LOW_INSIDE_HIGH.load(Ordering::SeqCst), 0);
            scars_test::test_succeed()
        })
        .start();
}
