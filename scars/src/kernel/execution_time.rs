//! Per-thread execution-time accounting and the budget monitor mechanism.
//!
//! Every core has a charging origin, [`ACCOUNT_START`]: the wall tick at
//! which the current interval began. The interval is charged and the origin
//! moved at the boundaries of every outermost interrupt, inside
//! [`interrupt_context`](crate::interrupt::interrupt_context): on entry,
//! after the current-interrupt slot is set, the interval goes to the running
//! thread's `execution_time`; on exit, before the slot is restored, it goes
//! to the core's [`INTERRUPT_CLOCK`]. A context switch runs inside an
//! interrupt, so a thread's run-slice spans the boundary that resumes it to
//! the next entry boundary; a nested interrupt observes `in_interrupt()` and
//! charges nothing. `ACCOUNT_START` is seeded in
//! [`Scheduler::start_on`](crate::kernel::scheduler::Scheduler) before the
//! first thread runs.
//!
//! A thread-context reader of the running thread's clock takes
//! `execution_time + (now - ACCOUNT_START)` as one coherent sample
//! ([`current_thread_clock`]): a boundary runs to completion between any two
//! of the reader's loads and moves the origin, so the origin is re-read after
//! the other loads and the sample retaken while it moved. All accesses to the
//! origin and the accumulator are `Relaxed`: every writer is a boundary of the
//! owning core. `INTERRUPT_CLOCK` is read cross-core; a stale read there is a
//! stale clock, nothing more.
//!
//! The budget monitor (`execution-time-monitor`) keeps per-thread state in
//! `RawThread::monitor_state`, under the preempt lock. A window opens at
//! `restart_monitor` with the thread's clock as its start. The scheduler
//! predicts the wall tick at which the running thread's window reaches its
//! budget — `now + (start + budget - clock)`, the crossing if it runs
//! uninterrupted — and folds it into the hardware alarm
//! (`RawScheduler::reprogram_alarm`); every thread switch, restart and cancel
//! re-aims it. The alarm pends a reschedule, whose `check_monitor` sends the
//! event when the window's CPU has reached the budget and marks the window
//! fired; an early alarm finds nothing and the trailing re-aim tries again,
//! never sooner than `MONITOR_MIN_SLACK`. A thread that holds the preempt
//! lock defers the reschedule, and the event with it.

use crate::kernel::hal::{CoreId, NUM_CORES, clock_ticks};
use crate::kernel::scheduler::Scheduler;
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::time::{Duration, Instant};

/// Per-core wall tick at which the current charging interval began. Written
/// and read on the owning core.
static ACCOUNT_START: [AtomicU64; NUM_CORES] = [const { AtomicU64::new(0) }; NUM_CORES];

/// Per-core aggregate time spent in interrupt handlers. Written by the owning
/// core, read cross-core.
static INTERRUPT_CLOCK: [AtomicU64; NUM_CORES] = [const { AtomicU64::new(0) }; NUM_CORES];

/// Seed the calling core's charging origin; from `start_on`, before the
/// first thread runs.
pub(crate) fn init_account_start() {
    ACCOUNT_START[CoreId::current().as_usize()].store(clock_ticks(), Ordering::Relaxed);
}

/// Entry boundary: charge the running thread the interval since the origin
/// and move the origin to now. Runs after the current-interrupt slot is set.
pub(crate) fn charge_thread_boundary() {
    let core = CoreId::current().as_usize();
    let now = clock_ticks();
    let start = ACCOUNT_START[core].swap(now, Ordering::Relaxed);
    Scheduler::current_thread_raw()
        .execution_time
        .fetch_add(now.saturating_sub(start), Ordering::Relaxed);
}

/// Exit boundary: charge the interrupt clock the interval since the origin
/// and move the origin to now. Runs before the current-interrupt slot is
/// restored.
pub(crate) fn charge_interrupt_boundary() {
    let core = CoreId::current().as_usize();
    let now = clock_ticks();
    let start = ACCOUNT_START[core].swap(now, Ordering::Relaxed);
    INTERRUPT_CLOCK[core].fetch_add(now.saturating_sub(start), Ordering::Relaxed);
}

/// The running thread's clock — `execution_time`, its accumulator, plus the
/// interval since the origin — and the tick it is current at, as one
/// coherent sample. In an interrupt the interval is the handler's own time.
/// Bounded by the boundaries landing in the sample.
pub(crate) fn current_thread_clock(execution_time: &AtomicU64) -> (Duration, Instant) {
    let origin = &ACCOUNT_START[CoreId::current().as_usize()];
    loop {
        let start = origin.load(Ordering::Relaxed);
        let accumulated = execution_time.load(Ordering::Relaxed);
        let now = clock_ticks();
        if origin.load(Ordering::Relaxed) == start {
            let clock = accumulated.saturating_add(now.saturating_sub(start));
            return (Duration::from_ticks(clock), Instant::from_ticks(now));
        }
    }
}

/// Interrupt time accumulated on `core`, in ticks.
pub(crate) fn interrupt_clock_ticks(core: CoreId) -> u64 {
    INTERRUPT_CLOCK[core.as_usize()].load(Ordering::Relaxed)
}
