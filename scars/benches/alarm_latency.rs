//! Interrupt latency under kernel alarm wakeups, on the ESP32-C6.
//!
//! SYSTIMER comparator 1, on counter unit 1, raises the measured
//! interrupt at the highest interrupt priority every `PERIOD`; its
//! handler re-arms it at a fixed phase. The handler records how late it
//! entered against the comparator's target, and how long a fixed
//! workload took it, which grows by whatever preempts the handler. Both
//! include one counter read, reported alone as `unit_read`. Each run
//! discards its first `WARMUP` interrupts, which fill the flash cache.
//! The quiet run has no timer armed. The timer run adds a timer set
//! whose one timer re-arms itself every `LOAD_PERIOD`, a period that
//! does not divide `PERIOD`: alarm wakeups that run an event handler.
//! The thread run adds a thread that delays for `LOAD_PERIOD` in a loop:
//! alarm wakeups that resume a thread, each after its delay syscall.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::sync::atomic::{AtomicU32, Ordering};
use scars::CoreId;
use scars::Stack;
use scars::events::{Events, WaitEvents};
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::{Esp32C6, pac};
use scars::prelude::*;
use scars::sync::{InterruptLock, InterruptMutex, OnceLock};
use scars::thread::{Thread, ThreadFn, ThreadRef};
use scars::time::{Duration, Instant};
use scars::timer::{TimerSet, TimerTuple};
use scars_bench::Measurement;
use scars_khal::InterruptController;

const STACK_SIZE: usize = 1024;

const IRQ_PRIORITY: Priority =
    Priority::interrupt(<Esp32C6 as InterruptController>::MAX_INTERRUPT_PRIORITY as u8);
const DRIVER_PRIORITY: Priority = Priority::thread(2);
const LOAD_PRIORITY: Priority = Priority::thread(1);
const TIMER_PRIORITY: Priority = Priority::interrupt(0);

/// The CPU line the comparator's source is routed to, clear of the
/// alarm's and the core-local interrupts' lines.
const LINE: u16 = 9;
const COMPARATOR: usize = 1;
const UNIT: usize = 1;

/// Measured interrupt period. Counter unit 1 counts at the kernel tick
/// rate, so a `Duration`'s ticks are unit ticks.
const PERIOD: Duration = Duration::from_micros(100);
/// How far ahead of the counter a re-armed target must be.
const LEAD: Duration = Duration::from_micros(20);
/// Kernel alarm period of the loaded runs.
const LOAD_PERIOD: Duration = Duration::from_micros(173);
/// Measured interrupts per run.
const SAMPLES: u32 = 20_000;
/// Interrupts each run takes before it measures.
const WARMUP: u32 = 64;
/// Iterations of the handler's fixed workload.
const WORK: u32 = 500;
/// Bound on one run.
const RUN_TIMEOUT: Duration = Duration::from_secs(20);

const DONE: Events = 1 << 0;
const START_LOAD: Events = 1 << 0;

/// One run's state, written by the handler while the run lasts and read
/// by the driver after it. Times are in unit ticks.
struct Run {
    target: u64,
    warmup: u32,
    remaining: u32,
    entry: Measurement,
    work: Measurement,
    /// Targets skipped because the handler ran past them.
    missed: u32,
}

static RUN: InterruptMutex<Run> = InterruptMutex::new(Run {
    target: 0,
    warmup: 0,
    remaining: 0,
    entry: Measurement::new(),
    work: Measurement::new(),
    missed: 0,
});

static DRIVER_THREAD: OnceLock<ThreadRef> = OnceLock::new();
static LOAD_THREAD: OnceLock<ThreadRef> = OnceLock::new();
static LOAD_WAKEUPS: AtomicU32 = AtomicU32::new(0);
static TIMER_WAKEUPS: AtomicU32 = AtomicU32::new(0);

fn systimer() -> &'static pac::systimer::RegisterBlock {
    // SAFETY: the bench alone drives counter unit 1 and comparator 1;
    // the shared `CONF` and `INT_ENA` are modified under the interrupt
    // lock or from the measured handler, which the khal's alarm
    // programming, under the local lock, neither preempts nor is
    // preempted by.
    unsafe { &*pac::SYSTIMER::PTR }
}

/// Latched read of counter unit 1.
fn unit_ticks() -> u64 {
    let st = systimer();
    loop {
        st.unit_op(UNIT).write(|w| w.update().set_bit());
        while !st.unit_op(UNIT).read().value_valid().bit_is_set() {}
        let lo = st.unit_value(UNIT).lo().read().bits();
        let hi = st.unit_value(UNIT).hi().read().bits();
        if lo == st.unit_value(UNIT).lo().read().bits() {
            return ((hi as u64) << 32) | lo as u64;
        }
    }
}

/// Load `target` into comparator 1, which latches a target only while
/// stopped.
fn arm(target: u64) {
    let st = systimer();
    st.conf().modify(|_, w| w.target1_work_en().clear_bit());
    st.trgt(COMPARATOR)
        .lo()
        .write(|w| unsafe { w.bits(target as u32) });
    st.trgt(COMPARATOR)
        .hi()
        .write(|w| unsafe { w.bits((target >> 32) as u32) });
    st.comp_load(COMPARATOR).write(|w| w.load().set_bit());
    st.conf().modify(|_, w| w.target1_work_en().set_bit());
}

fn setup() {
    let st = systimer();
    st.target_conf(COMPARATOR)
        .modify(|_, w| w.timer_unit_sel().set_bit().period_mode().clear_bit());
    InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
        st.conf().modify(|_, w| w.timer_unit1_work_en().set_bit());
        st.int_ena().modify(|_, w| w.target1().set_bit());
    });
    Esp32C6::map_source(pac::Interrupt::SYSTIMER_TARGET1 as u16, LINE);
}

/// The measured handler: time the entry and the workload, acknowledge
/// the comparator, and re-arm it one period on, or end the run.
fn on_interrupt() {
    let entered = unit_ticks();
    for i in 0..WORK {
        core::hint::black_box(i);
    }
    let finished = unit_ticks();

    systimer()
        .int_clr()
        .write(|w| w.target1().clear_bit_by_one());

    let mut run = RUN.lock();
    let target = run.target;
    if run.warmup > 0 {
        run.warmup -= 1;
    } else {
        run.entry.add_ns(entered.saturating_sub(target));
        run.work.add_ns(finished - entered);
        run.remaining -= 1;
    }
    if run.remaining == 0 {
        systimer()
            .conf()
            .modify(|_, w| w.target1_work_en().clear_bit());
        DRIVER_THREAD.get().unwrap().send_events(DONE);
        return;
    }
    let mut next = target + PERIOD.as_ticks();
    let now = unit_ticks();
    while next < now + LEAD.as_ticks() {
        next += PERIOD.as_ticks();
        run.missed += 1;
    }
    run.target = next;
    arm(next);
}

/// Report `m`, in unit ticks, in nanoseconds.
fn report(name: &str, m: &Measurement) {
    let ns = |ticks: u64| Duration::from_ticks(ticks).as_nanos();
    scars_bench::report(
        name,
        &Measurement {
            min_ns: ns(m.min_ns),
            max_ns: ns(m.max_ns),
            sum_ns: ns(m.sum_ns),
            iters: m.iters,
        },
    );
}

/// Report the time of one counter read, as back-to-back reads measure
/// it.
fn measure_unit_read() {
    let mut m = Measurement::new();
    for _ in 0..1000 {
        let first = unit_ticks();
        m.add_ns(unit_ticks() - first);
    }
    report("unit_read", &m);
}

/// Measure `SAMPLES` interrupts and report them under `entry` and
/// `work`.
fn measure(entry: &str, work: &str) {
    {
        let mut run = RUN.lock();
        run.entry = Measurement::new();
        run.work = Measurement::new();
        run.missed = 0;
        run.warmup = WARMUP;
        run.remaining = SAMPLES;
        run.target = unit_ticks() + PERIOD.as_ticks();
        arm(run.target);
    }
    let mut wait = WaitEvents::with_events(DONE);
    if wait.wait_until(Instant::now() + RUN_TIMEOUT).is_err() {
        scars_bench::bench_fail();
    }
    let run = RUN.lock();
    report(entry, &run.entry);
    report(work, &run.work);
    scars::printkln!("{}: missed {} targets", entry, run.missed);
}

type IrqF = impl InterruptHandlerFn;
type DriverF = impl ThreadFn;
type LoadF = impl ThreadFn;
type TimersF = impl TimerTuple;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static DRIVER_STACK: Stack<STACK_SIZE> = Stack::new();
static DRIVER: Thread<DRIVER_PRIORITY, DriverF> = Thread::new("driver");
static LOAD_STACK: Stack<STACK_SIZE> = Stack::new();
static LOAD: Thread<LOAD_PRIORITY, LoadF> = Thread::new("load");
static TIMERS: TimerSet<TIMER_PRIORITY, TimersF> = TimerSet::new();

#[scars::init]
#[define_opaque(IrqF, DriverF, LoadF, TimersF)]
fn init() {
    setup();
    IRQ_HANDLER.init(LINE).attach(on_interrupt).enable();

    let (load_timer,) = TIMERS.init().attach((|deadline| {
        TIMER_WAKEUPS.fetch_add(1, Ordering::Relaxed);
        Some(deadline + LOAD_PERIOD)
    },));

    let load = LOAD.init(LOAD_STACK.init()).attach(|| {
        WaitEvents::with_events(START_LOAD).wait();
        loop {
            scars::delay(LOAD_PERIOD);
            LOAD_WAKEUPS.fetch_add(1, Ordering::Relaxed);
        }
    });
    let _ = LOAD_THREAD.set(load.get_ref());

    let driver = DRIVER.init(DRIVER_STACK.init()).attach(move || {
        measure_unit_read();
        measure("irq_entry_quiet", "irq_work_quiet");

        load_timer.arm(Instant::now() + LOAD_PERIOD);
        measure("irq_entry_timer_load", "irq_work_timer_load");
        load_timer.cancel();
        scars::printkln!(
            "timer load: {} wakeups",
            TIMER_WAKEUPS.load(Ordering::Relaxed)
        );

        LOAD_THREAD.get().unwrap().send_events(START_LOAD);
        measure("irq_entry_thread_load", "irq_work_thread_load");
        scars::printkln!(
            "thread load: {} wakeups",
            LOAD_WAKEUPS.load(Ordering::Relaxed)
        );

        scars_bench::bench_done();
    });
    let _ = DRIVER_THREAD.set(driver.get_ref());

    load.start();
    driver.start();
}
