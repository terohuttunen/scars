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
//! The origin and the accumulators are [`CoreOwnedU64`]s: written by the
//! owning core alone, read by any core without a lock, and never through
//! a `critical-section`. A boundary moves the origin and charges an
//! accumulator under one hold of the core's local lock. A reader of the
//! running thread's clock takes `execution_time + (now - ACCOUNT_START)`
//! under the local lock too ([`current_thread_clock`]), so no boundary of
//! its core lands inside the sample. A read of another core's
//! `INTERRUPT_CLOCK` or of a thread running there is current as of that
//! core's last boundary.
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

use crate::kernel::core_owned::CoreOwnedU64;
use crate::kernel::hal::{CoreId, NUM_CORES, acquire_local_lock, clock_ticks, release_local_lock};
use crate::kernel::scheduler::Scheduler;
use crate::time::{Duration, Instant};

/// Per-core wall tick at which the current charging interval began. Owned
/// by its core, which alone reads it.
static ACCOUNT_START: [CoreOwnedU64; NUM_CORES] = [const { CoreOwnedU64::new(0) }; NUM_CORES];

/// Per-core aggregate time spent in interrupt handlers. Owned by its core,
/// read by any.
static INTERRUPT_CLOCK: [CoreOwnedU64; NUM_CORES] = [const { CoreOwnedU64::new(0) }; NUM_CORES];

/// Seed the calling core's charging origin; from `start_on`, before the
/// first thread runs.
pub(crate) fn init_account_start() {
    ACCOUNT_START[CoreId::current().as_usize()].replace(clock_ticks());
}

/// Entry boundary: charge the running thread the interval since the origin
/// and move the origin to now, under one hold of the local lock. Runs after
/// the current-interrupt slot is set.
pub(crate) fn charge_thread_boundary() {
    let core = CoreId::current().as_usize();
    // SAFETY: released at the end of this function, on this core.
    unsafe { acquire_local_lock() };
    let now = clock_ticks();
    let start = ACCOUNT_START[core].replace(now);
    Scheduler::current_thread_raw()
        .execution_time
        .add(now.saturating_sub(start));
    // SAFETY: pairs with the acquisition above.
    unsafe { release_local_lock() };
}

/// Exit boundary: charge the interrupt clock the interval since the origin
/// and move the origin to now, under one hold of the local lock. Runs
/// before the current-interrupt slot is restored.
pub(crate) fn charge_interrupt_boundary() {
    let core = CoreId::current().as_usize();
    // SAFETY: released at the end of this function, on this core.
    unsafe { acquire_local_lock() };
    let now = clock_ticks();
    let start = ACCOUNT_START[core].replace(now);
    INTERRUPT_CLOCK[core].add(now.saturating_sub(start));
    // SAFETY: pairs with the acquisition above.
    unsafe { release_local_lock() };
}

/// The running thread's clock — `execution_time`, its accumulator, plus the
/// interval since the origin — and the tick it is current at, sampled under
/// the local lock, which holds off the boundaries of the core. In an
/// interrupt the interval is the handler's own time.
pub(crate) fn current_thread_clock(execution_time: &CoreOwnedU64) -> (Duration, Instant) {
    let origin = &ACCOUNT_START[CoreId::current().as_usize()];
    // SAFETY: released below, on this core.
    unsafe { acquire_local_lock() };
    let start = origin.load();
    let accumulated = execution_time.load();
    let now = clock_ticks();
    // SAFETY: pairs with the acquisition above.
    unsafe { release_local_lock() };
    let clock = accumulated.saturating_add(now.saturating_sub(start));
    (Duration::from_ticks(clock), Instant::from_ticks(now))
}

/// Interrupt time accumulated on `core`, in ticks.
pub(crate) fn interrupt_clock_ticks(core: CoreId) -> u64 {
    INTERRUPT_CLOCK[core.as_usize()].load()
}
