pub mod event_queue;
#[cfg(feature = "multithreading")]
mod threads;
pub mod timers;
mod work_queue;
use crate::cell::{LockedCell, LockedRefCell, RefMut};
use crate::events::raw::RawEventHandler;
use crate::interrupt::{
    RawInterruptHandler, current_interrupt, in_interrupt, set_ceiling_threshold,
};
use crate::kernel::list::{LinkedList, LinkedListNode, LinkedListTag, impl_linked};
use crate::kernel::{
    RuntimeError, Stack, ThreadPriority,
    atomic_queue::{AtomicNode, AtomicQueue},
    hal::{self, Context, CoreId, set_alarm, start_first_thread},
    handle_runtime_error, syscall,
    waiter::{WaitQueueEntry, WaitQueueHandle, WaitQueueTag},
};
use crate::printkln;
use crate::priority::{AnyPriority, PriorityOpt};
use crate::sync::atomic::Ordering;
use crate::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize};
use crate::sync::lock::preempt_lock::is_preempt_allowed;
use crate::sync::lock::{interrupt_lock::CoreInterruptLockKey, preempt_lock::CorePreemptLockKey};
use crate::sync::{
    CoreInterruptLock, CorePreemptLock, PreemptLock, PreemptLockKey, Protected, RawCeilingLock,
};
use crate::thread::{
    IDLE_THREAD_ID, INVALID_THREAD_ID, RawThread, Thread, ThreadExecutionState, ThreadInfo,
};
use crate::{Duration, Instant};
use core::cell::SyncUnsafeCell;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::pin::Pin;
use core::ptr::NonNull;
use event_queue::PendingEventsQueue;
use scars_khal::{ContextInfo, CoreController};
pub(crate) use timers::RawKernelTimer;
pub use timers::{EventTimer, KernelTimer, KernelTimerHandler};
use timers::{TimerQueue, TimerQueueTag};
use work_queue::WorkQueue;
pub use work_queue::{PendingWorkEntry, PendingWorkHandler, RawPendingWorkEntry};

use super::hal::current_thread_context;

pub struct ExecStateTag {}

impl LinkedListTag for ExecStateTag {}

unsafe extern "C" {
    static _isr_stack_end: u8;
}

pub(crate) enum ExecutionContext {
    Interrupt(Pin<&'static RawInterruptHandler>),
    Thread(Pin<&'static RawThread>),
}

/// Returned in the `Err` arm of `Result<_, TimedOut>` when a
/// deadlined wait expired before completing.
#[cfg(feature = "multithreading")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedOut;

const RESCHEDULE_KIND_NONE: usize = 0;
const RESCHEDULE_KIND_YIELD_TO_HIGHER: usize = 1;
#[cfg(feature = "multithreading")]
const RESCHEDULE_KIND_YIELD_TO_EQUAL: usize = 2;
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

pub struct RawScheduler {
    // When thread execution state is Ready or Blocked, it is in the ready
    // queue or the blocked list respectively. Threads in Created or Started
    // state are not yet in any scheduler queue. On state Running, the thread
    // is the `current_thread`.

    // Threads that are ready to run are in the ready_queue sorted in descending
    // priority order.
    #[cfg(feature = "multithreading")]
    ready_queue: LinkedList<RawThread, ExecStateTag>,

    // Threads that are blocked in wait list, or waiting for timed wakeup, are in blocked
    // list sorted in descending lock priority order.
    #[cfg(feature = "multithreading")]
    blocked_list: LinkedList<RawThread, ExecStateTag>,

    // Currently running thread on state Running. Without multithreading the idle
    // thread is the only context, so `current_thread()` returns it instead.
    #[cfg(feature = "multithreading")]
    current_thread: Pin<&'static RawThread>,

    // A wakeup-time sorted queue of timers that are waiting to be woken up at a specific time.
    timer_queue: TimerQueue,

    idle_thread: Pin<&'static RawThread>,
}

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

    /// The currently running thread. Without multithreading this is always the
    /// idle thread (the sole execution context).
    #[cfg(feature = "multithreading")]
    fn current_thread(self: Pin<&Self>) -> Pin<&'static RawThread> {
        self.current_thread
    }

    #[cfg(not(feature = "multithreading"))]
    fn current_thread(self: Pin<&Self>) -> Pin<&'static RawThread> {
        self.idle_thread
    }

    fn timer_queue(self: Pin<&Self>) -> Pin<&LinkedList<RawKernelTimer, TimerQueueTag>> {
        unsafe { self.map_unchecked(|s| &s.timer_queue) }
    }

    pub(crate) fn timer_queue_mut(
        self: Pin<&mut Self>,
    ) -> Pin<&mut LinkedList<RawKernelTimer, TimerQueueTag>> {
        unsafe { self.map_unchecked_mut(|s| &mut s.timer_queue) }
    }

    pub(crate) fn reprogram_alarm(self: Pin<&Self>, pkey: PreemptLockKey<'_>) {
        let wall = self
            .timer_queue()
            .head()
            .and_then(|t| t.get_deadline(pkey))
            .map(|d| d.tick);
        // Merge the running thread's CPU-budget deadline (if any) so the
        // single hardware alarm fires for whichever comes first.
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
    fn current_monitor_deadline(self: Pin<&Self>, pkey: PreemptLockKey<'_>) -> Option<u64> {
        let config = self.current_thread.monitor?;
        let window = self.current_thread.monitor_state.get(pkey).window?;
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
    fn check_monitor(self: Pin<&Self>, pkey: PreemptLockKey<'_>) {
        let current = self.current_thread;
        let Some(config) = current.monitor else {
            return;
        };
        let mut state = current.monitor_state.get(pkey);
        let Some(mut window) = state.window else {
            return;
        };
        let consumed = Duration::from_ticks(current.execution_time.load(Ordering::Relaxed));
        if !window.fired && consumed >= window.start.saturating_add(config.budget) {
            config.sender.send_events(config.events);
            window.fired = true;
            state.window = Some(window);
            current.monitor_state.set(pkey, state);
        }
    }
}

impl RawScheduler {
    /// Drains the timer queue, firing every expired timer (which delivers
    /// its events to the registered handler). With `multithreading`, then
    /// runs `reschedule_threads` to apply any thread block, yield, or
    /// context switch indicated by `kind`.
    fn reschedule<'key>(mut self: Pin<&mut Self>, pkey: PreemptLockKey<'key>, kind: usize) {
        // Fire the running thread's monitor budget if it has been reached,
        // before the wakeup drain or `reschedule_threads` can change
        // `current_thread`. Its CPU clock was refreshed at this interrupt's
        // entry boundary.
        #[cfg(feature = "execution-time-monitor")]
        self.as_ref().check_monitor(pkey);

        // Wakeup sleeping threads that should have been woken up
        let now = Instant::now();
        loop {
            if let Some(sleeping_thread) = self.as_ref().timer_queue().head() {
                if let Some(wakeup_time) = sleeping_thread.get_deadline(pkey) {
                    if wakeup_time > now {
                        // No more threads to wake up
                        set_alarm(Some(wakeup_time.tick));
                        break;
                    }
                }
            } else {
                // Wakeup queue is empty, disable wakeup
                set_alarm(None);
                break;
            }

            if let Some(suspended) = self.as_mut().timer_queue_mut().pop_front() {
                self.as_mut().wakeup_timer(pkey, suspended)
            }
        }

        // Without multithreading there is no thread to block, yield, or
        // switch, so `kind` is unused.
        #[cfg(not(feature = "multithreading"))]
        let _ = kind;

        #[cfg(feature = "multithreading")]
        self.as_mut().reschedule_threads(pkey, kind);

        // Re-merge the alarm with the current thread's CPU budget and the next
        // wall-clock wakeup, reflecting any context switch just made.
        #[cfg(feature = "execution-time-monitor")]
        self.as_ref().reprogram_alarm(pkey);
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn threads(self: Pin<&Self>) -> impl Iterator<Item = Pin<&RawThread>> {
        // When the idle thread is current it would otherwise appear
        // twice (it is never in the ready queue).
        let current = (self.current_thread.thread_id != self.idle_thread.thread_id)
            .then_some(self.current_thread);
        Some(self.idle_thread)
            .into_iter()
            .chain(current.into_iter())
            .chain(self.ready_queue().cursor_front())
            .chain(self.blocked_list().cursor_front())
    }

    // Without multithreading the idle thread is the only context.
    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn threads(self: Pin<&Self>) -> impl Iterator<Item = Pin<&RawThread>> {
        Some(self.idle_thread).into_iter()
    }

    pub fn thread_info<'a, 'key: 'a>(
        self: Pin<&'a Self>,
        pkey: PreemptLockKey<'key>,
    ) -> impl Iterator<Item = ThreadInfo> {
        self.threads().map(move |thread| thread.get_info(pkey))
    }
}

use crate::kernel::hal::NUM_CORES;

static SCHEDULER_INITIALIZED: [AtomicBool; NUM_CORES] =
    [const { AtomicBool::new(false) }; NUM_CORES];

static SCHEDULERS: [SyncUnsafeCell<MaybeUninit<Scheduler>>; NUM_CORES] =
    [const { SyncUnsafeCell::new(MaybeUninit::uninit()) }; NUM_CORES];

/// Per-core scheduler.The per-core instance is selected via the SCHEDULERS
/// static array indexed by `CoreId::current()`.
pub struct Scheduler {
    // Core this scheduler instance belongs to. Set at construction in
    // `start_on`. Used for cross-core dispatch (e.g. waking a thread on
    // its own core's scheduler) and debug-asserts.
    pub core: CoreId,

    /// Work that could not be completed because of a lock.
    /// The operations will be completed when the preemption lock is released.
    deferred_work_queue: WorkQueue,

    /// Event handlers with pending events that need processing
    pending_events: PendingEventsQueue,

    // The kind of pending reschedule. Rescheduling may be triggered by different
    // events, but they are always executed either at the end of interrupt handling,
    // or when the preemption lock is released.
    pending_reschedule_kind: AtomicUsize,

    raw: Protected<RawScheduler, PreemptLock>,
}

impl Scheduler {
    fn new(core: crate::kernel::hal::CoreId, idle_thread: &'static RawThread) -> Scheduler {
        Scheduler {
            core,
            deferred_work_queue: WorkQueue::new(),
            pending_events: PendingEventsQueue::new(),
            pending_reschedule_kind: AtomicUsize::new(RESCHEDULE_KIND_NONE),
            raw: Protected::new(RawScheduler::new(idle_thread)),
        }
    }

    pub(super) fn start_on(core: crate::kernel::hal::CoreId) -> ! {
        let idle_thread = crate::kernel::idle::init_idle_thread(core);
        unsafe {
            let _ =
                (&mut *SCHEDULERS[core.as_usize()].get()).write(Scheduler::new(core, idle_thread));
        }
        SCHEDULER_INITIALIZED[core.as_usize()].store(true, Ordering::Release);
        // Seed the execution-time charging origin before the first thread
        // runs, so the first interrupt charges the idle thread only the
        // time it actually ran, not the entire since-boot tick count.
        #[cfg(feature = "execution-time")]
        crate::kernel::execution_time::init_account_start();
        let idle_context = idle_thread.context.as_ptr() as *mut _;
        start_first_thread(idle_context)
    }

    /// True once `start_on` has finished installing the calling core's
    /// scheduler instance. Reading scheduler state on a core whose
    /// scheduler has not yet been started is undefined behaviour, so
    /// the kernel fault handler uses it to dispatch to a
    /// `BootstrapContext` instead.
    pub(crate) fn is_initialized() -> bool {
        let core = CoreId::current().as_usize();
        SCHEDULER_INITIALIZED[core].load(Ordering::Acquire)
    }

    fn instance() -> &'static Scheduler {
        // SAFETY: The scheduler for this core is initialized in `start_on`.
        let core = CoreId::current().as_usize();
        unsafe { (&*SCHEDULERS[core].get()).assume_init_ref() }
    }

    fn pin_instance() -> Pin<&'static Scheduler> {
        Pin::static_ref(Scheduler::instance())
    }

    /// Borrow the scheduler instance belonging to `core`. The caller is
    /// responsible for ensuring that core's scheduler has been started;
    /// this is used by cross-core dispatch paths where the scheduler is
    /// known to be live.
    fn instance_for(core: crate::kernel::hal::CoreId) -> &'static Scheduler {
        unsafe { (&*SCHEDULERS[core.as_usize()].get()).assume_init_ref() }
    }

    fn raw_pin(self: Pin<&'static Self>) -> Pin<&'static Protected<RawScheduler, PreemptLock>> {
        // SAFETY: `raw` is a field of the pinned per-core Scheduler.
        unsafe { self.map_unchecked(|s| &s.raw) }
    }

    /// The calling core's currently-running thread, as a raw static
    /// reference. Used by execution-time accounting at interrupt boundaries,
    /// where the preempt lock is not held. The read is sound on the local core
    /// only: a context switch always runs from inside an interrupt context, so
    /// none is in flight at an outermost boundary.
    #[cfg(feature = "execution-time")]
    pub(crate) fn current_thread_raw() -> &'static RawThread {
        unsafe { Pin::new_unchecked(&*Scheduler::instance().raw.as_ptr()) }
            .current_thread()
            .get_ref()
    }

    /// Reprogram the local-core alarm given the preempt lock, from outside a
    /// scheduler borrow. Used by the execution-time monitor controls, which run
    /// synchronously in thread context under [`PreemptLock`]. The shared read of
    /// the scheduler is sound on the local core: `timer_queue` is mutated only
    /// under the preempt lock (held here), and no `&mut RawScheduler` is live in
    /// thread context.
    #[cfg(feature = "execution-time-monitor")]
    pub(crate) fn reprogram_alarm_local(pkey: PreemptLockKey<'_>) {
        unsafe { Pin::new_unchecked(&*Scheduler::instance().raw.as_ptr()) }.reprogram_alarm(pkey);
    }

    pub(crate) fn current_execution_context() -> ExecutionContext {
        match current_interrupt() {
            Some(interrupt_context) => ExecutionContext::Interrupt(unsafe {
                Pin::new_unchecked(interrupt_context.as_ref())
            }),
            None => ExecutionContext::Thread(
                unsafe { Pin::new_unchecked(&*Scheduler::instance().raw.as_ptr()) }
                    .current_thread(),
            ),
        }
    }

    /// Ceiling threshold, read from the live hardware register. A thread
    /// switch writes this register directly, bypassing [`Self::set_ceiling`].
    /// `Thread(_)` and `None` share one hardware value; unmasked reads
    /// back as `None`, which round-trips through `set_ceiling` either way.
    pub(crate) fn get_ceiling() -> PriorityOpt {
        let threshold = hal::get_interrupt_threshold();
        if threshold as usize >= hal::MAX_INTERRUPT_PRIORITY {
            PriorityOpt::none()
        } else {
            PriorityOpt::interrupt(threshold)
        }
    }

    /// Set ceiling priority, updating the hardware threshold.
    pub(crate) fn set_ceiling(ceiling: PriorityOpt) {
        crate::interrupt::set_ceiling_threshold(ceiling);
    }

    #[cfg(feature = "priority-inheritance")]
    pub(crate) fn thread_priority_changed<'key>(
        pkey: PreemptLockKey<'key>,
        thread: Pin<&'static RawThread>,
    ) {
        Self::pin_instance()
            .raw_pin()
            .with_pin_key(pkey, |pkey, mut pin_scheduler| {
                match thread.state.get(pkey) {
                    ThreadExecutionState::Ready => {
                        pin_scheduler.as_mut().reinsert_to_ready_queue(pkey, thread);

                        if let Some(ready_thread) = pin_scheduler.as_ref().ready_queue().head() {
                            if pin_scheduler.current_thread.priority(pkey)
                                < ready_thread.priority(pkey)
                            {
                                // Rescheduling will be executed when preemption lock is released
                                Self::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER);
                            }
                        }
                    }
                    ThreadExecutionState::Blocked => {
                        pin_scheduler.reinsert_to_blocked_queue(pkey, thread);
                    }
                    _ => (),
                }
            })
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn cond_reschedule<'key>(pkey: PreemptLockKey<'key>) {
        // May be reached while the raw scheduler is already borrowed:
        // kernel drain code releases a kernel-acquired ceiling lock
        // from inside a scheduler borrow, and the release path lands
        // here. Those paths perform their own preemption checks, so
        // skip silently instead of raising `RecursiveLock`.
        let _ = Self::pin_instance()
            .raw_pin()
            .try_with_pin_key(pkey, |pkey, scheduler| {
                let pin_scheduler = scheduler.as_ref();

                if let Some(ready_thread) = pin_scheduler.ready_queue().head() {
                    if pin_scheduler.current_thread.priority(pkey) < ready_thread.priority(pkey) {
                        // Rescheduling will be executed when preemption lock is released
                        Self::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER);
                    }
                }
            });
    }

    // Without multithreading there is no ready queue to yield to; a ceiling-lock
    // release can never make a higher-priority thread runnable.
    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn cond_reschedule(_pkey: PreemptLockKey<'_>) {}

    pub(crate) fn set_pending_reschedule(kind: usize) {
        // The service call cannot run while the preempt lock is held, so
        // a drain-driven block never commits: the caller returns still
        // armed. A looping caller then re-arms an entry that is already
        // linked, and the rest return without having waited. Reject it
        // here, as the delay and event-wait paths do.
        #[cfg(feature = "multithreading")]
        if (kind & RESCHEDULE_KIND_BLOCK_CURRENT) != 0 && !is_preempt_allowed() {
            crate::runtime_error!(RuntimeError::BlockingForbidden);
        }

        let scheduler = Scheduler::instance();
        scheduler
            .pending_reschedule_kind
            .fetch_or(kind, Ordering::Relaxed);

        // If preemption lock is being held, context switch is not allowed until
        // preemption lock is released. Pending reschedule will be handled at
        // that time.
        if is_preempt_allowed() {
            hal::pend_service_call();
        }
    }

    pub(crate) fn is_reschedule_pending() -> bool {
        let scheduler = Scheduler::instance();
        scheduler.pending_reschedule_kind.load(Ordering::Relaxed) != RESCHEDULE_KIND_NONE
    }

    /// Post `ops` to `target`'s `deferred_work_queue`. Producer-safe
    /// from any core; [`AtomicWorkQueue`] is MPSC.
    ///
    /// The service call is pended on `target` whenever the post might
    /// otherwise sit: remote targets always need the IPI; same-core
    /// posts made outside a held preempt lock need a local pend so a
    /// drain runs without waiting for an unrelated lock release. A
    /// same-core post inside a held preempt lock skips the pend — the
    /// lock's release path drains the queue.
    ///
    /// The handler's [`PendingWorkHandler::complete`] runs under
    /// `target`'s preempt lock and owns any ceiling-based re-deferral,
    /// which it expresses by calling this function again from inside
    /// the dispatch.
    #[cfg(feature = "multithreading")]
    pub(crate) fn schedule_deferred_operation_on(
        target: CoreId,
        pending_work: Pin<&RawPendingWorkEntry>,
        ops: u32,
    ) {
        Scheduler::instance_for(target)
            .deferred_work_queue
            .queue_work(pending_work, ops);
        if target != CoreId::current() {
            hal::pend_service_call_on(target);
        } else if is_preempt_allowed() {
            hal::pend_service_call();
        }
    }

    pub(crate) fn is_deferred_work_pending() -> bool {
        let scheduler = Scheduler::instance();
        scheduler.deferred_work_queue.work_pending()
    }

    /// Retry trigger for deferred kernel work. Called when a thread
    /// releases a wait list's nesting lock: a wake the drain re-queued
    /// because that thread held the list (the `Protected` in-use guard)
    /// can proceed once the guard clears, so pend a fresh drain. Gated
    /// on `is_preempt_allowed` so a drain's own preempt-lock release
    /// never re-pends the service call it is running in.
    pub(crate) fn retry_deferred_work() {
        let scheduler = Scheduler::instance();
        if scheduler.deferred_work_queue.has_deferred() && is_preempt_allowed() {
            hal::pend_service_call();
        }
    }

    /// Drain everything the local kernel has queued for dispatch:
    /// pending event handlers, deferred-work queue, and any pending
    /// reschedule. Single entry point for both `_kernel_syscall_handler`
    /// and `_kernel_service_call_handler`. Resolves the local scheduler
    /// once and reuses it across all three sweeps.
    pub(crate) fn process_pending_work() {
        let scheduler: &'static Scheduler = Scheduler::instance();
        let raw_pin = Pin::static_ref(scheduler).raw_pin();

        // Pending event-handler queue. No preempt lock needed; handlers
        // run in their own event-handler context.
        scheduler.pending_events.process_pending_events();

        // Deferred-work queue. One drain pass per entry; bail when
        // someone else holds the preempt lock (their release path
        // will pick up the rest). Entries blocked behind a ceiling
        // stay queued behind the `deferred` marker and are retried
        // when a ceiling lock is released — not by re-pending from
        // here, which would spin the service call against a ceiling
        // held by the preempted thread.
        if scheduler.deferred_work_queue.has_work() {
            let _ = raw_pin
                .try_with_pin(|pkey, raw| scheduler.deferred_work_queue.complete_work(pkey, raw));
        }

        // Pending reschedule. Take the kind and apply it under the raw
        // lock; if another context holds that lock, put the bits back
        // and re-pend so its release path picks them up. `Relaxed`: the
        // word is written, read and taken on the owning core only.
        let kind = scheduler
            .pending_reschedule_kind
            .swap(RESCHEDULE_KIND_NONE, Ordering::Relaxed);
        if kind != RESCHEDULE_KIND_NONE {
            if raw_pin
                .try_with_pin(|pkey, raw| raw.reschedule(pkey, kind))
                .is_err()
            {
                // Re-pend without going through `set_pending_reschedule`,
                // which would re-resolve the instance.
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
    // Thread or ISR context
    pub(crate) fn resume_thread(thread: Pin<&'static RawThread>) {
        if thread.core != CoreId::current() {
            // Foreign-core target: drop the op onto the owning core's
            // deferred-work queue. The target's
            // `RawThread::PendingWorkHandler::complete` will run
            // `sched.try_resume_thread(pkey, this)` against its own
            // scheduler instance, honoring every per-core invariant.
            thread.schedule_deferred_op(RawThread::OP_RESUME);
            return;
        }
        let result = Self::pin_instance()
            .raw_pin()
            .try_with_pin(|pkey, raw| raw.try_resume_thread(pkey, thread));
        match result {
            // Lock acquired and operation completed inline.
            Ok(Ok(())) => (),
            // Lock acquired but the ceiling blocked us; defer through
            // the work queue.
            Ok(Err(())) => {
                thread.schedule_deferred_op(RawThread::OP_RESUME);
            }
            // Lock held by another context — defer; the lock-release
            // path will drain.
            Err(_) => {
                thread.schedule_deferred_op(RawThread::OP_RESUME);
            }
        }
    }

    /// Block the current thread until `wakeup_time`. Runs in the
    /// syscall handler. Raises `BlockingForbidden` when the calling
    /// thread holds the preempt lock and `IdleThreadSuspend` from the
    /// idle thread.
    pub(crate) fn delay_thread_until(wakeup_time: Instant) {
        if Self::pin_instance()
            .raw_pin()
            .try_with_pin(|pkey, raw| raw.delay_thread_until(pkey, wakeup_time))
            .is_err()
        {
            crate::runtime_error!(RuntimeError::BlockingForbidden);
        }
    }
}

impl Scheduler {
    // Pre-emption
    // ISR context
    pub(crate) fn wakeup_scheduler_isr() {
        Scheduler::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER);
    }
}

#[cfg(feature = "multithreading")]
impl Scheduler {
    // Yield current thread
    // ISR context
    pub(crate) fn yield_current_thread_isr() {
        // Yielding can switch to another thread with equal priority
        Scheduler::set_pending_reschedule(
            RESCHEDULE_KIND_YIELD_TO_EQUAL | RESCHEDULE_KIND_YIELD_TO_HIGHER,
        );
    }

    /// Commit-site helper: stash `deadline` on the current thread so
    /// `block_current`'s `take_pending_block_deadline` picks it up.
    /// Must be called from thread context.
    pub(crate) fn set_current_pending_block_deadline(deadline: Option<Instant>) {
        PreemptLock::with(|pkey| match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => t.set_pending_block_deadline(pkey, deadline),
            ExecutionContext::Interrupt(_) => {
                crate::runtime_error!(RuntimeError::InterruptHandlerViolation);
            }
        });
    }

    /// Unlink the current thread from the wait list it armed on and
    /// clear the arm. For an arm that is abandoned instead of committed
    /// to a block; the wake paths disarm themselves.
    pub(crate) fn disarm_current_wait() {
        PreemptLock::with(|pkey| {
            let ExecutionContext::Thread(thread) = Scheduler::current_execution_context() else {
                return;
            };
            let Some(handle) = thread.wait_queue.get(pkey) else {
                return;
            };
            let entry = thread.get_wait_entry();
            // SAFETY: `handle` was written by the arm that this call
            // undoes, so it still refers to a live wait list.
            if unsafe { handle.try_remove(pkey, entry) }.is_err() {
                panic!("Cannot disarm an abandoned wait");
            }
            thread.disarm_wait(pkey);
        });
    }

    pub(crate) fn take_last_wait_timed_out() -> Result<(), TimedOut> {
        PreemptLock::with(|pkey| match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => {
                if t.take_wait_timed_out(pkey) {
                    Err(TimedOut)
                } else {
                    Ok(())
                }
            }
            ExecutionContext::Interrupt(_) => Ok(()),
        })
    }

    /// Wait for events on the current thread. Runs in the syscall
    /// handler. Raises `BlockingForbidden` when the calling thread
    /// holds the preempt lock, and `IdleThreadSuspend` from the idle
    /// thread when the wait may suspend.
    pub(crate) fn wait_current_thread_event_isr(
        wait_events: *mut crate::WaitEvents,
        deadline: Option<Instant>,
        nonblocking: bool,
    ) {
        if Self::pin_instance()
            .raw_pin()
            .try_with_pin(|pkey, raw| {
                raw.wait_current_thread_event(pkey, wait_events, deadline, nonblocking)
            })
            .is_err()
        {
            crate::runtime_error!(RuntimeError::BlockingForbidden);
        }
    }
}

#[allow(dead_code)]
pub fn print_threads() {
    printkln!("NAME       PRI  STATUS ENTRY");
    Scheduler::pin_instance()
        .raw_pin()
        .with_pin(|pkey, scheduler| {
            let pin_scheduler = scheduler.as_ref();
            for info in pin_scheduler.thread_info(pkey) {
                printkln!(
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
