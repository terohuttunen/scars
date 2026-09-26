//! An interrupt keeps running correctly while kernel alarms fire around
//! it, on the ESP32-C6. SYSTIMER comparator 1, on counter unit 1, raises
//! the measured interrupt every `PERIOD` in period mode; a timer set
//! re-arms itself every `LOAD_PERIOD`, so the kernel alarm line
//! regularly asserts while the measured interrupt is being taken. The
//! handler counts its runs; the test ends after `LOAD_RUNS` timer runs
//! and checks that the measured interrupt kept pace.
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
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars::timer::{TimerSet, TimerTuple};
use scars_test::stack;

const IRQ_PRIORITY: Priority = Priority::interrupt(3);
const TIMER_PRIORITY: Priority = Priority::interrupt(0);
const CHECKER_PRIORITY: Priority = Priority::thread(1);

/// The CPU line the comparator's source is routed to, clear of the
/// alarm's and the core-local interrupts' lines.
const LINE: u16 = 9;
const COMPARATOR: usize = 1;

/// Measured interrupt period. Counter unit 1 counts at the kernel tick
/// rate, so a `Duration`'s ticks are unit ticks.
const PERIOD: Duration = Duration::from_micros(25);
const LOAD_PERIOD: Duration = Duration::from_micros(97);
const LOAD_RUNS: u32 = 20_000;

static IRQ_RUNS: AtomicU32 = AtomicU32::new(0);
static TIMER_RUNS: AtomicU32 = AtomicU32::new(0);

fn systimer() -> &'static pac::systimer::RegisterBlock {
    // SAFETY: the test alone drives counter unit 1 and comparator 1; the
    // shared `CONF` and `INT_ENA` are modified under the interrupt lock.
    unsafe { &*pac::SYSTIMER::PTR }
}

/// Run comparator 1 in period mode on counter unit 1, its interrupt
/// routed to `LINE`.
fn start_comparator() {
    let st = systimer();
    st.target_conf(COMPARATOR).write(|w| unsafe {
        w.timer_unit_sel()
            .set_bit()
            .period_mode()
            .set_bit()
            .period()
            .bits(PERIOD.as_ticks() as u32)
    });
    Esp32C6::map_source(pac::Interrupt::SYSTIMER_TARGET1 as u16, LINE);
    InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
        st.conf().modify(|_, w| w.timer_unit1_work_en().set_bit());
        st.int_ena().modify(|_, w| w.target1().set_bit());
        st.comp_load(COMPARATOR).write(|w| w.load().set_bit());
        st.conf().modify(|_, w| w.target1_work_en().set_bit());
    });
}

type IrqF = impl InterruptHandlerFn;
type TimersF = impl TimerTuple;
type CheckerF = impl ThreadFn;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static TIMERS: TimerSet<TIMER_PRIORITY, TimersF> = TimerSet::new();
static CHECKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(IrqF, TimersF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    IRQ_HANDLER
        .init(LINE)
        .attach(|| {
            systimer()
                .int_clr()
                .write(|w| w.target1().clear_bit_by_one());
            IRQ_RUNS.fetch_add(1, Ordering::Relaxed);
        })
        .enable();

    let (load,) = TIMERS.init().attach((|deadline| {
        TIMER_RUNS.fetch_add(1, Ordering::Relaxed);
        Some(deadline + LOAD_PERIOD)
    },));

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            start_comparator();
            let start = Instant::now();
            load.arm(start + LOAD_PERIOD);
            while TIMER_RUNS.load(Ordering::Relaxed) < LOAD_RUNS {
                scars::delay(Duration::from_millis(10));
            }
            load.cancel();
            let elapsed = start.elapsed();
            // The measured interrupt ran at least half as often as its
            // period allows.
            let expected = elapsed.div_duration(PERIOD);
            assert!(IRQ_RUNS.load(Ordering::Relaxed) as u64 * 2 >= expected);
            scars_test::test_succeed()
        })
        .start();
}
