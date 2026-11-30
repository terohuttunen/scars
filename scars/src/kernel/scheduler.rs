//! Per-core scheduler: one core's thread run queues, kernel timer queue,
//! deferred-work queue and pending event-handler queue, and the service
//! call that drains them.
//!
//! One [`Scheduler`] per core, installed by `start_on` before the core's
//! first thread runs and reached through `CoreId::current()`. Its
//! [`RawScheduler`] is a [`PinProtected`] under the core's [`CorePreemptLock`]:
//! every queue move, thread state change and timer reposition happens
//! inside one borrow of it, on the owning core, with the core's key.
//!
//! Invariants held across the module:
//!
//! - A thread is in at most one run queue, by state: `Ready` in
//!   `ready_queue`, `Blocked` in `blocked_list`, `Running` as
//!   `current_thread`; `Created` and `Started` threads are in none. The
//!   idle thread is never queued: it is `Ready` whenever it is not
//!   running.
//! - `ready_queue` is ordered by descending priority. Within a priority
//!   band a preempted thread is ahead of the rest, which keep arrival
//!   order.
//! - `blocked_list` keeps arrival order. No blocked thread holds a
//!   ceiling lock, and no thread holding one yields: a ceiling-lock
//!   holder is the current thread or a preempted thread in
//!   `ready_queue`, and a thread's priority is at or above every ceiling
//!   it holds.
//! - The current thread is switched out for a ready thread above its
//!   priority, for one at its priority on a yield, and on a block for
//!   the ready queue's head or, with the queue empty, the idle thread.
//! - The kernel timer queue is ordered by deadline and the hardware
//!   alarm is programmed for its head.
//!
//! Work that arrives outside the raw borrow is a request: a reschedule
//! kind ORed into `pending_reschedule_kind`, an entry posted to the
//! deferred-work queue, or a handler queued for its events. The service
//! call, [`Scheduler::process_pending_work`], applies them on the
//! owning core under the preempt lock. A request made with the lock
//! free pends the service call; one made while the lock is held is
//! pended by the lock's release. Reschedule requests are made on the
//! owning core from any context; deferred work and event queueing
//! accept any core.

pub mod event_queue;
#[cfg(feature = "multithreading")]
mod threads;
pub mod timers;
mod work_queue;
#[cfg(feature = "execution-time-monitor")]
use crate::Duration;
use crate::Instant;
#[cfg(feature = "multithreading")]
use crate::fault::{KernelPanic, kernel_panic};
use crate::interrupt::{RawInterruptHandler, current_interrupt};
use crate::kernel::hal::{self, CoreId, set_alarm, start_first_thread};
use crate::kernel::list::{LinkedList, LinkedListTag};
use crate::println;
use crate::priority::PriorityOpt;
use crate::sync::atomic::Ordering;
use crate::sync::atomic::{AtomicBool, AtomicUsize};
use crate::sync::lock::preempt_lock::is_preempt_allowed;
use crate::sync::{CorePreemptLock, CorePreemptLockKey, PinProtected};
use crate::thread::{RawThread, ThreadExecutionState, ThreadInfo};
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::pin::Pin;
use event_queue::PendingEventsQueue;
pub use timers::EventTimer;
pub(crate) use timers::RawKernelTimer;
#[cfg(feature = "multithreading")]
pub use timers::{KernelTimer, KernelTimerHandler};
use timers::{TimerQueue, TimerQueueTag};
#[cfg(feature = "multithreading")]
pub use work_queue::RawPendingWorkEntry;
use work_queue::WorkQueue;
pub use work_queue::{PendingWorkEntry, PendingWorkHandler};

/// Tag of the run-queue link in [`RawThread`] and of the deferred-work
/// queue link in [`RawPendingWorkEntry`].
pub struct ExecStateTag {}

impl LinkedListTag for ExecStateTag {}

unsafe extern "C" {
    static _isr_stack_end: u8;
}

/// The context the calling code runs in on the calling core: the
/// interrupt handler being dispatched, or the current thread.
pub(crate) enum ExecutionContext {
    Interrupt(Pin<&'static RawInterruptHandler>),
    Thread(Pin<&'static RawThread>),
}

impl ExecutionContext {
    /// The context's control block: the interrupt handler's or the
    /// thread's.
    pub(crate) fn as_ptr(&self) -> *const () {
        match self {
            ExecutionContext::Interrupt(handler) => {
                handler.get_ref() as *const RawInterruptHandler as *const ()
            }
            ExecutionContext::Thread(thread) => thread.get_ref() as *const RawThread as *const (),
        }
    }
}

/// Returned in the `Err` arm of `Result<_, TimedOut>` when a
/// deadlined wait expired before completing.
#[cfg(feature = "multithreading")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedOut;

/// Reschedule kinds. ORed into `Scheduler::pending_reschedule_kind` by
/// the requesters and applied together by `RawScheduler::reschedule`.
const RESCHEDULE_KIND_NONE: usize = 0;
/// Switch to a ready thread above the current thread's priority.
const RESCHEDULE_KIND_YIELD_TO_HIGHER: usize = 1;
/// Switch to a ready thread at or above the current thread's priority;
/// the current thread re-enters its band at the tail.
#[cfg(feature = "multithreading")]
const RESCHEDULE_KIND_YIELD_TO_EQUAL: usize = 2;
/// Suspend the current thread on the wait it armed; see
/// `RawScheduler::block_current`.
#[cfg(feature = "multithreading")]
pub(crate) const RESCHEDULE_KIND_BLOCK_CURRENT: usize = 4;

/// Least distance of a budget alarm from now: 10 µs, or one tick below
/// 100 kHz.
#[cfg(feature = "execution-time-monitor")]
const MONITOR_MIN_SLACK: Duration = Duration::from_ticks({
    let s = hal::TICK_FREQ_HZ / 100_000;
    if s == 0 { 1 } else { s }
});

/// The earlier of two optional alarm deadlines.
#[cfg(feature = "execution-time-monitor")]
fn min_option(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, b) => b,
    }
}

/// One core's queues. Every method runs inside the `PinProtected` borrow
/// of the core's [`Scheduler`] with the core's preempt-lock key, so the
/// queues and the thread states they imply change under one lock.
pub struct RawScheduler {
    /// Threads in `Ready` state, by descending priority; within a band a
    /// preempted thread ahead of the rest, which keep arrival order.
    /// Written by `insert_to_ready_queue`, `reinsert_to_ready_queue`, and
    /// the pops of `reschedule_threads` and `suspend_current`.
    #[cfg(feature = "multithreading")]
    ready_queue: LinkedList<RawThread, ExecStateTag>,

    /// Threads in `Blocked` state, waiting on a wait queue or a deadline,
    /// in arrival order. None holds a ceiling lock: every block checks
    /// its thread first. Written by `insert_to_blocked_queue`,
    /// `try_wakeup_thread` and `try_resume_thread`.
    #[cfg(feature = "multithreading")]
    blocked_list: LinkedList<RawThread, ExecStateTag>,

    /// The thread in `Running` state. Written by `switch_thread`.
    #[cfg(feature = "multithreading")]
    current_thread: Pin<&'static RawThread>,

    /// Armed kernel timers by ascending deadline; the hardware alarm is
    /// programmed for the head. Written by `timer_reconfigured` and the
    /// expiry drain in `reschedule`.
    timer_queue: TimerQueue,

    /// The core's idle thread. Never queued; runs whenever no ready
    /// thread is eligible.
    idle_thread: Pin<&'static RawThread>,
}

// SAFETY: the thread references are `Send` by `RawThread: Sync`; the
// lists hold pointers to `'static` threads and timers and are reached
// only through the owning core's `PinProtected`, under its preempt lock.
unsafe impl Send for RawScheduler {}

impl RawScheduler {
    pub(crate) fn new(idle_thread: &'static RawThread) -> RawScheduler {
        RawScheduler {
            #[cfg(feature = "multithreading")]
            ready_queue: LinkedList::new(),
            #[cfg(feature = "multithreading")]
            blocked_list: LinkedList::new(),
            #[cfg(feature = "multithreading")]
            current_thread: Pin::static_ref(idle_thread),
            timer_queue: LinkedList::new(),
            idle_thread: Pin::static_ref(idle_thread),
        }
    }

    /// The thread in `Running` state. Without `multithreading` the idle
    /// thread is the sole thread context.
    #[cfg(feature = "multithreading")]
    fn current_thread(self: Pin<&Self>) -> Pin<&'static RawThread> {
        self.current_thread
    }

    #[cfg(not(feature = "multithreading"))]
    fn current_thread(self: Pin<&Self>) -> Pin<&'static RawThread> {
        self.idle_thread
    }

    fn timer_queue(self: Pin<&Self>) -> Pin<&LinkedList<RawKernelTimer, TimerQueueTag>> {
        // SAFETY: structural pin projection; the list never moves out of
        // the pinned scheduler.
        unsafe { self.map_unchecked(|s| &s.timer_queue) }
    }

    pub(crate) fn timer_queue_mut(
        self: Pin<&mut Self>,
    ) -> Pin<&mut LinkedList<RawKernelTimer, TimerQueueTag>> {
        // SAFETY: as in `timer_queue`.
        unsafe { self.map_unchecked_mut(|s| &mut s.timer_queue) }
    }

    /// Program the hardware alarm for the earliest pending deadline: the
    /// timer queue's head and, with `execution-time-monitor`, the running
    /// thread's budget. Disables the alarm when there is none.
    pub(crate) fn reprogram_alarm(self: Pin<&Self>, pkey: CorePreemptLockKey<'_>) {
        let wall = self
            .timer_queue()
            .head()
            .and_then(|t| t.get_deadline(pkey))
            .map(|d| d.tick);
        #[cfg(feature = "execution-time-monitor")]
        let deadline = min_option(wall, self.current_monitor_deadline(pkey));
        #[cfg(not(feature = "execution-time-monitor"))]
        let deadline = wall;
        set_alarm(deadline);
    }

    /// Wall tick at which the running thread's open window reaches its budget
    /// if it runs uninterrupted, at least `MONITOR_MIN_SLACK` away. `None`
    /// without a monitor, an open unfired window, or a crossing within the
    /// clock's range.
    #[cfg(feature = "execution-time-monitor")]
    fn current_monitor_deadline(self: Pin<&Self>, pkey: CorePreemptLockKey<'_>) -> Option<u64> {
        let config = self.current_thread.monitor?;
        let window = self.current_thread.monitor_state(pkey).window?;
        if window.fired {
            return None;
        }
        let target = window.start.saturating_add(config.budget);
        let (consumed, now) = crate::kernel::execution_time::current_thread_clock(
            &self.current_thread.execution_time,
        );
        let remaining = target.saturating_sub(consumed).max(MONITOR_MIN_SLACK);
        Some(now.checked_add(remaining)?.tick)
    }

    /// Send the running thread's budget event and mark its window fired when
    /// the window's CPU has reached the budget.
    #[cfg(feature = "execution-time-monitor")]
    fn check_monitor(self: Pin<&Self>, pkey: CorePreemptLockKey<'_>) {
        let current = self.current_thread;
        let Some(config) = current.monitor else {
            return;
        };
        let mut state = current.monitor_state(pkey);
        let Some(mut window) = state.window else {
            return;
        };
        let consumed = Duration::from_ticks(current.execution_time.load());
        if !window.fired && consumed >= window.start.saturating_add(config.budget) {
            config.sender.send_events(config.events);
            window.fired = true;
            state.window = Some(window);
            current.set_monitor_state(pkey, state);
        }
    }
}

impl RawScheduler {
    /// Apply a pending reschedule: expire every kernel timer whose
    /// deadline has passed, program the alarm for the next one, and,
    /// with `multithreading`, apply `kind` through `reschedule_threads`.
    /// Runs in the service call. Bounded by the number of expired timers.
    fn reschedule<'key>(mut self: Pin<&mut Self>, pkey: CorePreemptLockKey<'key>, kind: usize) {
        // Checks the thread the interrupt preempted, ahead of any switch.
        #[cfg(feature = "execution-time-monitor")]
        self.as_ref().check_monitor(pkey);

        let now = Instant::now();
        loop {
            if let Some(timer) = self.as_ref().timer_queue().head() {
                if let Some(deadline) = timer.get_deadline(pkey) {
                    if deadline > now {
                        set_alarm(Some(deadline.tick));
                        break;
                    }
                }
            } else {
                set_alarm(None);
                break;
            }

            if let Some(expired) = self.as_mut().timer_queue_mut().pop_front() {
                self.as_mut().wakeup_timer(pkey, expired)
            }
        }

        // Without `multithreading` there is no thread to block, yield or
        // switch.
        #[cfg(not(feature = "multithreading"))]
        let _ = kind;

        #[cfg(feature = "multithreading")]
        self.as_mut().reschedule_threads(pkey, kind);

        // The budget deadline belongs to the thread switched in.
        #[cfg(feature = "execution-time-monitor")]
        self.as_ref().reprogram_alarm(pkey);
    }

    /// Every thread of the core: the idle thread, the current thread,
    /// the ready queue and the blocked list.
    #[cfg(feature = "multithreading")]
    pub(crate) fn threads(self: Pin<&Self>) -> impl Iterator<Item = Pin<&RawThread>> {
        // The idle thread is listed once, as `idle_thread`.
        let current = (self.current_thread.thread_id != self.idle_thread.thread_id)
            .then_some(self.current_thread);
        Some(self.idle_thread)
            .into_iter()
            .chain(current.into_iter())
            .chain(self.ready_queue().cursor_front())
            .chain(self.blocked_list().cursor_front())
    }

    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn threads(self: Pin<&Self>) -> impl Iterator<Item = Pin<&RawThread>> {
        Some(self.idle_thread).into_iter()
    }

    /// A [`ThreadInfo`] snapshot of every thread of the core.
    pub fn thread_info<'a, 'key: 'a>(
        self: Pin<&'a Self>,
        pkey: CorePreemptLockKey<'key>,
    ) -> impl Iterator<Item = ThreadInfo> {
        self.threads().map(move |thread| thread.get_info(pkey))
    }
}

use crate::kernel::hal::NUM_CORES;

/// One [`Scheduler`] per core. `install` writes a core's slot once and
/// publishes it. `current` hands the calling core its own scheduler;
/// `queues_of` hands another core the cross-core queues of one.
struct Schedulers {
    /// Written once, by `install` on the slot's core; read through shared
    /// references alone afterwards.
    slots: [UnsafeCell<MaybeUninit<Scheduler>>; NUM_CORES],
    /// Per-core flag that the core's slot is written. Set by `install`
    /// with `Release` after the write; read by `is_installed` with
    /// `Acquire`, so a reader that observes `true` observes the instance.
    installed: [AtomicBool; NUM_CORES],
}

// SAFETY: a slot is written once, by `install` on its core before any
// reader of it runs. Afterwards a core's `Scheduler` is reached as a
// whole on that core alone, through `current`; another core reaches only
// its `deferred_work_queue` and `pending_events`, through `queues_of`.
unsafe impl Sync for Schedulers
where
    WorkQueue: Sync,
    PendingEventsQueue: Sync,
{
}

impl Schedulers {
    const fn new() -> Schedulers {
        Schedulers {
            slots: [const { UnsafeCell::new(MaybeUninit::uninit()) }; NUM_CORES],
            installed: [const { AtomicBool::new(false) }; NUM_CORES],
        }
    }

    /// Write `core`'s slot and publish it.
    ///
    /// # Safety
    /// Once per core, on `core`, before any reader of the slot runs.
    unsafe fn install(&self, core: CoreId, scheduler: Scheduler) {
        // SAFETY: the caller's guarantee: no reference to the slot exists.
        let _ = unsafe { (*self.slots[core.as_usize()].get()).write(scheduler) };
        self.installed[core.as_usize()].store(true, Ordering::Release);
    }

    /// Whether `core`'s slot is installed.
    fn is_installed(&self, core: CoreId) -> bool {
        self.installed[core.as_usize()].load(Ordering::Acquire)
    }

    /// The calling core's scheduler.
    ///
    /// # Safety
    /// The calling core's `install` has run, and happens before this read.
    unsafe fn current(&self) -> &Scheduler {
        // SAFETY: the caller's guarantee; the slot is not written again.
        unsafe { (*self.slots[CoreId::current().as_usize()].get()).assume_init_ref() }
    }

    /// `core`'s deferred-work and pending-events queues.
    ///
    /// # Safety
    /// `core`'s `install` has run, and happens before this read.
    unsafe fn queues_of(&self, core: CoreId) -> (&WorkQueue, &PendingEventsQueue) {
        let scheduler = self.slots[core.as_usize()].get().cast::<Scheduler>();
        // SAFETY: the caller's guarantee; the slot is not written again.
        // The projections borrow the two queues alone.
        unsafe {
            (
                &(*scheduler).deferred_work_queue,
                &(*scheduler).pending_events,
            )
        }
    }
}

static SCHEDULERS: Schedulers = Schedulers::new();

/// One core's scheduler: its request queues and its `RawScheduler`.
/// `instance` selects the calling core's from `SCHEDULERS`.
pub struct Scheduler {
    /// Operations on threads and timers posted from any context or core.
    /// Drained by the service call under the preempt lock; an entry
    /// whose wait queue a preempted thread holds is re-queued and
    /// retried when that thread releases the queue's lock.
    deferred_work_queue: WorkQueue,

    /// Interrupt-priority event handlers with events to run. Drained by
    /// the service call, each handler in its own context.
    pending_events: PendingEventsQueue,

    /// OR of the `RESCHEDULE_KIND_*` requested since the last drain.
    /// Written by `set_pending_reschedule`, read by
    /// `is_reschedule_pending` and taken by `process_pending_work`, all
    /// on the owning core, so `Relaxed` suffices.
    pending_reschedule_kind: AtomicUsize,

    /// The queues, under the core's preempt lock.
    raw: PinProtected<RawScheduler, CorePreemptLock>,
}

impl Scheduler {
    fn new(idle_thread: &'static RawThread) -> Scheduler {
        Scheduler {
            deferred_work_queue: WorkQueue::new(),
            pending_events: PendingEventsQueue::new(),
            pending_reschedule_kind: AtomicUsize::new(RESCHEDULE_KIND_NONE),
            raw: PinProtected::new(RawScheduler::new(idle_thread)),
        }
    }

    /// Install `core`'s scheduler and start its idle thread. Runs once
    /// per core, on that core, before any thread or interrupt handler of
    /// the core runs. Never returns.
    pub(super) fn start_on(core: crate::kernel::hal::CoreId) -> ! {
        let idle_thread = crate::kernel::idle::init_idle_thread(core);
        // SAFETY: `start_on` runs once per core, on `core`, before any
        // thread or interrupt handler of the core reads its scheduler.
        unsafe { SCHEDULERS.install(core, Scheduler::new(idle_thread)) };
        // The charging origin is seeded before the first thread runs, so
        // the first interrupt charges the idle thread the time it ran.
        #[cfg(feature = "execution-time")]
        crate::kernel::execution_time::init_account_start();
        let idle_context = idle_thread.context.as_ptr() as *mut _;
        // SAFETY: the context of the `'static` idle thread, which
        // `init_idle_thread` initialized; `start_on` runs once per core.
        unsafe { start_first_thread(idle_context) }
    }

    /// True once `start_on` has installed the calling core's scheduler.
    /// The kernel fault handler reads it to select a `BootstrapContext`
    /// for a fault taken before that point, when the slot is
    /// uninitialized.
    pub(crate) fn is_initialized() -> bool {
        SCHEDULERS.is_installed(CoreId::current())
    }

    /// The calling core's scheduler.
    fn instance() -> &'static Scheduler {
        // SAFETY: every caller runs on the calling core after its
        // `start_on` installed the slot, in program order.
        unsafe { SCHEDULERS.current() }
    }

    fn pin_instance() -> Pin<&'static Scheduler> {
        Pin::static_ref(Scheduler::instance())
    }

    /// The deferred-work and pending-events queues of `core`, for a
    /// cross-core post.
    fn queues_of(
        core: crate::kernel::hal::CoreId,
    ) -> (&'static WorkQueue, &'static PendingEventsQueue) {
        // SAFETY: the HAL's initialization launches every core and waits
        // for its `start_on` before the default core runs `init`, so
        // every slot is installed before any caller runs.
        unsafe { SCHEDULERS.queues_of(core) }
    }

    fn raw_pin(
        self: Pin<&'static Self>,
    ) -> Pin<&'static PinProtected<RawScheduler, CorePreemptLock>> {
        // SAFETY: structural pin projection; `raw` never moves out of the
        // pinned scheduler.
        unsafe { self.map_unchecked(|s| &s.raw) }
    }

    /// Whether `thread` is the calling core's idle thread. Any context on
    /// a core whose `start_on` has run.
    pub(crate) fn is_idle_thread(thread: &RawThread) -> bool {
        // SAFETY: a place read of `idle_thread`, which `start_on` writes
        // with the slot and nothing writes again.
        let idle_thread = unsafe { (*Scheduler::instance().raw.as_ptr()).idle_thread };
        core::ptr::eq(thread, idle_thread.get_ref())
    }

    /// The calling core's running thread, read without the preempt lock.
    /// For execution-time accounting at interrupt boundaries: a context
    /// switch runs inside an interrupt, so none is in flight at an
    /// outermost boundary and `current_thread` is stable there.
    #[cfg(feature = "execution-time")]
    pub(crate) fn current_thread_raw() -> &'static RawThread {
        // SAFETY: the read is of a field written only by `switch_thread`,
        // which runs in the syscall and service-call handlers of this
        // core; the caller's interrupt boundary is outside both.
        unsafe { Pin::new_unchecked(&*Scheduler::instance().raw.as_ptr()) }
            .current_thread()
            .get_ref()
    }

    /// `reprogram_alarm` from thread context, holding the preempt lock.
    #[cfg(feature = "execution-time-monitor")]
    pub(crate) fn reprogram_alarm_local(pkey: CorePreemptLockKey<'_>) {
        // SAFETY: `timer_queue` is written only under the preempt lock,
        // which `pkey` holds, and no `&mut RawScheduler` is live in
        // thread context.
        unsafe { Pin::new_unchecked(&*Scheduler::instance().raw.as_ptr()) }.reprogram_alarm(pkey);
    }

    /// The context of the calling code on the calling core. Any context.
    pub(crate) fn current_execution_context() -> ExecutionContext {
        match current_interrupt() {
            // SAFETY: interrupt handlers are `'static` and never move.
            Some(interrupt_context) => ExecutionContext::Interrupt(unsafe {
                Pin::new_unchecked(interrupt_context.as_ref())
            }),
            None => ExecutionContext::Thread(
                // SAFETY: as in `current_thread_raw`: the caller is in
                // thread context, so no switch is in flight on this core.
                unsafe { Pin::new_unchecked(&*Scheduler::instance().raw.as_ptr()) }
                    .current_thread(),
            ),
        }
    }

    /// Calls `f` with each thread of the calling core: the running thread,
    /// the ready threads by descending priority, the blocked threads, and
    /// the idle thread, at most `limit` of them. Read without the preempt
    /// lock, for the fault report.
    ///
    /// # Safety
    /// The caller is the fault path on the calling core, with the core's
    /// interrupts masked, after its `start_on`. The queues are written
    /// only on the core, and no writer runs while the fault path does.
    pub(crate) unsafe fn fault_threads(limit: usize, f: &mut dyn FnMut(&RawThread)) {
        // SAFETY: the caller's guarantee; `start_on` installed the slot.
        let raw = unsafe { Pin::new_unchecked(&*Scheduler::instance().raw.as_ptr()) };
        let current = raw.current_thread();
        let threads = core::iter::once(current);
        #[cfg(feature = "multithreading")]
        let threads = threads
            .chain(raw.ready_queue().cursor_front())
            .chain(raw.blocked_list().cursor_front());
        let idle = (!core::ptr::eq(current.get_ref(), raw.idle_thread.get_ref()))
            .then_some(raw.idle_thread);
        for thread in threads.chain(idle).take(limit) {
            f(&thread)
        }
    }

    /// Ceiling threshold, read from the live hardware register. A thread
    /// switch writes this register directly, bypassing [`Self::set_ceiling`].
    /// `Thread(_)` and `None` share one hardware value; unmasked reads
    /// back as `None`, which round-trips through `set_ceiling` either way.
    pub(crate) fn get_ceiling() -> PriorityOpt {
        match hal::get_interrupt_threshold() {
            Some(threshold) => PriorityOpt::interrupt(threshold),
            None => PriorityOpt::none(),
        }
    }

    /// Write `ceiling` to the hardware threshold. The kernel's one writer
    /// of the threshold: `ceiling` is no lower than the interrupt ceiling
    /// held by the context that runs on this core when it returns.
    pub(crate) fn set_ceiling(ceiling: PriorityOpt) {
        // SAFETY: the callers pass the ceiling in force once the call
        // returns: an acquisition the ceiling it takes, a release or a
        // section's end the one it restores. A thread switch passes the
        // outgoing thread's, which the exception return saves into that
        // thread's context before it loads the incoming thread's.
        unsafe { crate::interrupt::set_ceiling_threshold(ceiling) };
    }

    /// Re-queue `thread` on its core after its effective priority
    /// changed: a ready thread at its new band, a blocked thread at its
    /// new wait-list rank. Pends a yield when the ready queue's head
    /// outranks the current thread. Raises
    /// `LockAlreadyHeld` from inside a scheduler borrow.
    #[cfg(feature = "priority-inheritance")]
    pub(crate) fn thread_priority_changed<'key>(
        pkey: CorePreemptLockKey<'key>,
        thread: Pin<&'static RawThread>,
    ) {
        Self::pin_instance()
            .raw_pin()
            .with_key(pkey, |pkey, mut pin_scheduler| match thread.state(pkey) {
                ThreadExecutionState::Ready => {
                    pin_scheduler.as_mut().reinsert_to_ready_queue(pkey, thread);

                    if let Some(ready_thread) = pin_scheduler.as_ref().ready_queue().head() {
                        if pin_scheduler.current_thread.priority(pkey) < ready_thread.priority(pkey)
                        {
                            Self::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER);
                        }
                    }
                }
                ThreadExecutionState::Blocked => {
                    pin_scheduler.reinsert_to_wait_queue(pkey, thread);
                }
                _ => (),
            })
    }

    /// Pend a yield when the ready queue's head outranks the current
    /// thread. For a lock release that may have lowered the current
    /// thread's priority. Skipped inside a scheduler borrow: the drain
    /// that releases a kernel-acquired ceiling lock from there makes its
    /// own preemption check.
    #[cfg(feature = "multithreading")]
    pub(crate) fn cond_reschedule<'key>(pkey: CorePreemptLockKey<'key>) {
        let _ = Self::pin_instance()
            .raw_pin()
            .try_with_key(pkey, |pkey, scheduler| {
                let pin_scheduler = scheduler.as_ref();

                if let Some(ready_thread) = pin_scheduler.ready_queue().head() {
                    if pin_scheduler.current_thread.priority(pkey) < ready_thread.priority(pkey) {
                        Self::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER);
                    }
                }
            });
    }

    /// Without `multithreading` there is no ready queue to yield to.
    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn cond_reschedule(_pkey: CorePreemptLockKey<'_>) {}

    /// Request a reschedule of `kind` on the calling core. Any context.
    /// Pends the service call when the preempt lock is free; a held
    /// lock's release pends it. Raises `BlockedUnderLock` for
    /// `RESCHEDULE_KIND_BLOCK_CURRENT` while the lock is held, the
    /// threshold is raised or interrupts are disabled, each of which
    /// holds off the service call.
    pub(crate) fn set_pending_reschedule(kind: usize) {
        #[cfg(feature = "multithreading")]
        if (kind & RESCHEDULE_KIND_BLOCK_CURRENT) != 0
            && (!is_preempt_allowed()
                || hal::get_interrupt_threshold().is_some()
                || !hal::interrupt_status())
        {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }

        let scheduler = Scheduler::instance();
        scheduler
            .pending_reschedule_kind
            .fetch_or(kind, Ordering::Relaxed);

        if is_preempt_allowed() {
            hal::pend_service_call();
        }
    }

    /// Whether a reschedule is requested on the calling core.
    pub(crate) fn is_reschedule_pending() -> bool {
        let scheduler = Scheduler::instance();
        scheduler.pending_reschedule_kind.load(Ordering::Relaxed) != RESCHEDULE_KIND_NONE
    }

    /// Post `ops` for `pending_work` to `target`'s deferred-work queue.
    /// Any context, any core. Pends `target`'s service call, except for
    /// a same-core post under a held preempt lock, which the lock's
    /// release pends.
    ///
    /// The entry's [`PendingWorkHandler::complete`] runs under `target`'s
    /// preempt lock and re-ORs the ops it cannot complete into the
    /// entry's mask for the next drain.
    #[cfg(feature = "multithreading")]
    pub(crate) fn schedule_deferred_operation_on(
        target: CoreId,
        pending_work: Pin<&RawPendingWorkEntry>,
        ops: u32,
    ) {
        let (deferred_work_queue, _) = Scheduler::queues_of(target);
        deferred_work_queue.queue_work(pending_work, ops);
        if target != CoreId::current() {
            hal::pend_service_call_on(target);
        } else if is_preempt_allowed() {
            hal::pend_service_call();
        }
    }

    /// Whether the calling core's deferred-work queue holds a new post.
    /// Excludes entries re-queued by a drain, which
    /// [`retry_deferred_work`](Self::retry_deferred_work) covers.
    pub(crate) fn is_deferred_work_pending() -> bool {
        let scheduler = Scheduler::instance();
        scheduler.deferred_work_queue.work_pending()
    }

    /// Pend a drain for the entries a previous drain re-queued. Called
    /// by a thread releasing a wait queue's nesting lock: an entry
    /// re-queued because that thread held the queue can complete once
    /// the queue is free. Skipped while the preempt lock is held, so a
    /// drain's own release does not re-pend the service call it runs
    /// in.
    pub(crate) fn retry_deferred_work() {
        let scheduler = Scheduler::instance();
        if scheduler.deferred_work_queue.has_deferred() && is_preempt_allowed() {
            hal::pend_service_call();
        }
    }

    /// Drain the calling core's requests: the pending event handlers,
    /// the deferred-work queue, and the pending reschedule. The body of
    /// the service call; runs in its interrupt context. Bounded by the
    /// queued handlers, the queued entries and the expired timers.
    ///
    /// The event handlers run outside the preempt lock, each in its own
    /// context. The two other sweeps borrow the raw scheduler; when a
    /// preempted thread holds the preempt lock, the deferred work stays
    /// queued and the reschedule kind is put back, and that thread's
    /// release pends the service call again. An entry the drain
    /// re-queued behind a held wait queue is retried by
    /// [`retry_deferred_work`](Self::retry_deferred_work) on the
    /// holder's release.
    pub(crate) fn process_pending_work() {
        let scheduler: &'static Scheduler = Scheduler::instance();
        let raw_pin = Pin::static_ref(scheduler).raw_pin();

        scheduler.pending_events.process_pending_events();

        if scheduler.deferred_work_queue.has_work() {
            let _ = raw_pin
                .try_with(|pkey, raw| scheduler.deferred_work_queue.complete_work(pkey, raw));
        }

        let kind = scheduler
            .pending_reschedule_kind
            .swap(RESCHEDULE_KIND_NONE, Ordering::Relaxed);
        if kind != RESCHEDULE_KIND_NONE {
            if raw_pin
                .try_with(|pkey, raw| raw.reschedule(pkey, kind))
                .is_err()
            {
                scheduler
                    .pending_reschedule_kind
                    .fetch_or(kind, Ordering::Relaxed);
                if is_preempt_allowed() {
                    hal::pend_service_call();
                }
            }
        }
    }
}

#[cfg(feature = "multithreading")]
impl Scheduler {
    /// Make `thread` ready on its core. Any context, any core. Completes
    /// inline when the caller is on the thread's core and can borrow the
    /// raw scheduler; every other case posts `OP_RESUME` to the thread's
    /// core, whose drain runs `try_resume_thread`.
    pub(crate) fn resume_thread(thread: Pin<&'static RawThread>) {
        if thread.core != CoreId::current() {
            thread.schedule_deferred_op(RawThread::OP_RESUME);
            return;
        }
        let result = Self::pin_instance()
            .raw_pin()
            .try_with(|pkey, raw| raw.try_resume_thread(pkey, thread));
        match result {
            Ok(Ok(())) => (),
            // The wait queue is held: the drain retries on its release.
            Ok(Err(())) => {
                thread.schedule_deferred_op(RawThread::OP_RESUME);
            }
            // The raw scheduler is held: its release pends the drain.
            Err(_) => {
                thread.schedule_deferred_op(RawThread::OP_RESUME);
            }
        }
    }

    /// Resume `thread`, a thread of the calling core, when its pending
    /// events satisfy the wait it has published; see
    /// `RawThread::check_events`. Decided under the preempt lock, against
    /// the thread's `WaitEvents::finalize_wait`, which takes the events
    /// and clears the published wait: the thread does not run between
    /// the read of its wait and the resume. A held preempt lock or wait
    /// list posts `OP_CHECK_EVENTS`, whose drain decides.
    pub(crate) fn check_thread_events(thread: Pin<&'static RawThread>) {
        let decided = Self::pin_instance()
            .raw_pin()
            .try_with(|pkey, raw| thread.check_events(pkey, raw));
        if !matches!(decided, Ok(Ok(()))) {
            thread.schedule_deferred_op(RawThread::OP_CHECK_EVENTS);
        }
    }

    /// Block the current thread until `wakeup_time`. Runs in the
    /// syscall handler. Raises `BlockedUnderLock` when the calling
    /// thread holds the preempt lock or a ceiling lock and
    /// `IdleThreadBlocked` from the idle thread.
    pub(crate) fn delay_thread_until(wakeup_time: Instant) {
        if Self::pin_instance()
            .raw_pin()
            .try_with(|pkey, raw| raw.delay_thread_until(pkey, wakeup_time))
            .is_err()
        {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }
    }
}

impl Scheduler {
    /// The alarm interrupt's request: expire the timers and yield to a
    /// thread they made ready.
    pub(crate) fn wakeup_scheduler_isr() {
        Scheduler::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER);
    }
}

#[cfg(feature = "multithreading")]
impl Scheduler {
    /// Raise `IdleThreadBlocked` from the idle thread, `init` included,
    /// and `BlockedUnderLock` when the calling thread holds the preempt
    /// lock or a ceiling lock, or runs with interrupts disabled or the
    /// threshold raised. Every call that may block checks its caller with
    /// this, ahead of any block and whether or not it then blocks, so the
    /// fault does not depend on the state the call finds. Thread context;
    /// raises `NotInThread` from an interrupt handler.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub(crate) fn check_may_block() {
        let ExecutionContext::Thread(thread) = Scheduler::current_execution_context() else {
            crate::runtime_error!(RuntimeError::NotInThread);
        };
        if Scheduler::is_idle_thread(&thread) {
            crate::runtime_error!(RuntimeError::IdleThreadBlocked);
        }
        if !Scheduler::is_block_unmasked() {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }
        // The preempt lock is free, and its ceiling, the top of the thread
        // range, is at or above every thread ceiling the thread holds.
        if CorePreemptLock::with(|pkey| thread.held_ceiling(pkey)).is_some() {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }
    }

    /// Whether the service call that commits a block runs on the calling
    /// core: the preempt lock is free, interrupts are enabled and the
    /// threshold is unmasked.
    pub(crate) fn is_block_unmasked() -> bool {
        is_preempt_allowed() && hal::interrupt_status() && hal::get_interrupt_threshold().is_none()
    }

    /// The yield syscall's request: switch to a ready thread at or above
    /// the current priority.
    pub(crate) fn yield_current_thread_isr() {
        Scheduler::set_pending_reschedule(
            RESCHEDULE_KIND_YIELD_TO_EQUAL | RESCHEDULE_KIND_YIELD_TO_HIGHER,
        );
    }

    /// Record `deadline` for the current thread's next drain-driven
    /// block; `block_current` takes it. Thread context; raises
    /// `NotInThread` from an interrupt handler.
    pub(crate) fn set_current_pending_block_deadline(deadline: Option<Instant>) {
        CorePreemptLock::with(|pkey| match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => t.set_pending_block_deadline(pkey, deadline),
            ExecutionContext::Interrupt(_) => {
                crate::runtime_error!(RuntimeError::NotInThread);
            }
        });
    }

    /// Unlink the current thread from the wait queue it armed on and
    /// clear the arm, for an arm abandoned without a block. Thread
    /// context; raises `NotInThread` from an interrupt
    /// handler. Returns for an unarmed thread. The wake paths disarm
    /// the arms they consume.
    pub(crate) fn disarm_current_wait() {
        CorePreemptLock::with(|pkey| {
            let ExecutionContext::Thread(thread) = Scheduler::current_execution_context() else {
                crate::runtime_error!(RuntimeError::NotInThread);
            };
            let Some(handle) = thread.wait_queue(pkey) else {
                return;
            };
            let entry = thread.get_wait_entry();
            // SAFETY: `handle` was written by the arm that this call
            // undoes, so it still refers to a live wait queue.
            if unsafe { handle.try_remove(pkey, entry) }.is_err() {
                kernel_panic(&KernelPanic::NodeNotLinked);
            }
            thread.disarm_wait(pkey);
        });
    }

    /// Take the current thread's timed-out flag: `Err(TimedOut)` when
    /// the timer ended its last block. Thread context; raises
    /// `NotInThread` from an interrupt handler.
    pub(crate) fn take_last_wait_timed_out() -> Result<(), TimedOut> {
        CorePreemptLock::with(|pkey| match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => {
                if t.take_wait_timed_out(pkey) {
                    Err(TimedOut)
                } else {
                    Ok(())
                }
            }
            ExecutionContext::Interrupt(_) => {
                crate::runtime_error!(RuntimeError::NotInThread);
            }
        })
    }

    /// Wait for events on the current thread. Runs in the syscall
    /// handler. Raises `BlockedUnderLock` when the calling thread
    /// holds the preempt lock, or a ceiling lock when the wait may
    /// suspend, and `IdleThreadBlocked` from the idle thread when the
    /// wait may suspend.
    pub(crate) fn wait_current_thread_event_isr(
        wait_events: *mut crate::WaitEvents,
        deadline: Option<Instant>,
        nonblocking: bool,
    ) {
        if Self::pin_instance()
            .raw_pin()
            .try_with(|pkey, raw| {
                raw.wait_current_thread_event(pkey, wait_events, deadline, nonblocking)
            })
            .is_err()
        {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }
    }
}

/// Print every thread of the calling core. Any context outside a
/// scheduler borrow; raises `LockAlreadyHeld` inside one.
#[allow(dead_code)]
pub fn print_threads() {
    println!("NAME       PRI  STATUS ENTRY");
    Scheduler::pin_instance().raw_pin().with(|pkey, scheduler| {
        let pin_scheduler = scheduler.as_ref();
        for info in pin_scheduler.thread_info(pkey) {
            println!(
                "{} {}   {} {:x}",
                info.name,
                info.base_priority,
                match info.state {
                    ThreadExecutionState::Running => "Exec ",
                    ThreadExecutionState::Ready => "Ready",
                    ThreadExecutionState::Blocked => "Block",
                    _ => "?",
                },
                info.entry as usize,
            );
        }
    });
}
