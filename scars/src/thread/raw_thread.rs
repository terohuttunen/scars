#[cfg(feature = "priority-inheritance")]
use super::InheritanceLockListTag;
#[cfg(feature = "raii-locks")]
use super::LockListTag;
#[cfg(feature = "multithreading")]
use super::ThreadRef;
use super::{INVALID_THREAD_ID, ThreadInfo};
use crate::cell::LockedCell;
#[cfg(feature = "execution-time-monitor")]
use crate::events::sender::EventSender;
use crate::events::{AtomicEvents, Events, sender::EventReceiver};
#[cfg(feature = "multithreading")]
use crate::fault::{KernelPanic, kernel_panic};
#[cfg(feature = "execution-time")]
use crate::kernel::core_owned::CoreOwnedU64;
#[cfg(any(feature = "raii-locks", feature = "priority-inheritance"))]
use crate::kernel::list::LinkedList;
use crate::kernel::{
    Priority, hal,
    scheduler::RawScheduler,
    scheduler::{PendingWorkEntry, PendingWorkHandler},
    stack::StackRefMut,
};
use crate::local::LocalStorage;
use crate::priority::PriorityOpt;
#[cfg(feature = "priority-inheritance")]
use crate::sync::CoreInheritanceLock;
#[cfg(any(feature = "raii-locks", feature = "priority-inheritance"))]
use crate::sync::PinProtected;
#[cfg(feature = "raii-locks")]
use crate::sync::RawCeilingLock;
use crate::sync::atomic::{AtomicPtr, Ordering};
use crate::sync::{CorePreemptLock, CorePreemptLockKey};
use crate::task::ExecutorHandle;
use crate::task::executor::RawExecutor;
#[cfg(feature = "execution-time")]
use crate::time::Duration;
use core::mem::MaybeUninit;
use core::pin::Pin;
#[cfg(feature = "multithreading")]
use {
    crate::events::WaitEvents,
    crate::kernel::wait_queue::{WaitQueueEntry, WaitQueueEntryHandler, WaitQueueHandle},
    crate::kernel::{
        hal::CoreId,
        list::{Node, impl_linked},
        scheduler::{
            ExecStateTag, KernelTimer, KernelTimerHandler, RawPendingWorkEntry, Scheduler,
        },
    },
    crate::time::Instant,
    core::ptr,
};

#[derive(PartialEq, Eq, Hash, Copy, Clone, Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(C)]
pub enum ThreadExecutionState {
    /// The initial state after thread creation. Memory has been allocated,
    /// but does not yet have an initialized closure. A thread that has been
    /// created but not started, cannot become ready.
    Created,

    /// Thread has been started. The thread has an initialized closure.
    Started,

    /// Thread is ready to run
    Ready,

    /// Thread is running
    Running,

    /// Thread is blocked in a WaitQueue or sleeping and waiting for wakeup.
    Blocked,
}

/// Monitor configuration, set by the builder: `events` go to `sender` when a
/// window's CPU reaches `budget`.
#[cfg(feature = "execution-time-monitor")]
#[derive(Copy, Clone)]
pub(crate) struct ExecutionTimeMonitor {
    pub(crate) budget: Duration,
    pub(crate) sender: EventSender,
    pub(crate) events: Events,
}

/// Monitor state: the longest completed window and the open one.
#[cfg(feature = "execution-time-monitor")]
#[derive(Copy, Clone)]
pub(crate) struct MonitorState {
    /// Observed worst-case execution time: the largest CPU consumed in any
    /// completed window. Updated when a window closes; cleared only by an
    /// explicit reset.
    pub(crate) wcet: Duration,
    /// The open measurement window, or `None` before the first restart and
    /// after a cancel.
    pub(crate) window: Option<MonitorWindow>,
}

#[cfg(feature = "execution-time-monitor")]
impl MonitorState {
    pub(crate) const fn new() -> Self {
        Self {
            wcet: Duration::ZERO,
            window: None,
        }
    }
}

/// One open measurement window.
#[cfg(feature = "execution-time-monitor")]
#[derive(Copy, Clone)]
pub(crate) struct MonitorWindow {
    /// The thread's CPU clock when this window began.
    pub(crate) start: Duration,
    /// Whether the budget event has already fired in this window.
    pub(crate) fired: bool,
}

/// A monitor operation, applied to [`MonitorState`] under the preempt lock.
#[cfg(feature = "execution-time-monitor")]
#[derive(Copy, Clone)]
pub(crate) enum MonitorOp {
    /// Close the open window into `wcet`, then open a new one.
    Restart,
    /// Close the open window into `wcet` and stop measuring.
    Cancel,
    /// Clear the observed-WCET high-water mark.
    ResetWcet,
}

/// Per-thread kernel data. CORE-erased: stored in the per-core
/// scheduler's intrusive queues without static `CORE` typing. The
/// runtime `core: u8` field is the truth; per-method wrong-core
/// checks raise [`RuntimeError::WrongCore`] before any cell access.
#[repr(align(16))]
#[repr(C)]
pub(crate) struct RawThread {
    pub thread_id: u32,

    // Thread name
    pub name: &'static str,

    pub main_fn: *const (),

    pub stack: MaybeUninit<StackRefMut>,

    // Thread base priority
    pub base_priority: Priority,

    // Core this thread is bound to. The scheduler enqueues this thread
    // into the per-core ready/blocked lists indexed by `core`; the
    // thread runs only on that core. All cell accessors check
    // `pkey.core == self.core` before touching the cells.
    pub core: crate::kernel::hal::CoreId,

    // Nesting ceiling lock priority
    nesting_lock_priority: LockedCell<PriorityOpt, CorePreemptLock>,

    /// The locks the thread holds, which it tracks as it takes them.
    #[cfg(feature = "track-locks")]
    pub(crate) lock_tracker: crate::kernel::lock_tracking::LockTracker,

    #[cfg(feature = "priority-inheritance")]
    inherited_priority: LockedCell<PriorityOpt, CorePreemptLock>,

    // Effective priority of the thread. This is the maximum of the base priority and the
    // priority of any lock held by the thread.
    priority: LockedCell<Priority, CorePreemptLock>,

    // List of scoped ceiling locks which this thread is the current owner of. Ordered in descending
    // ceiling priority order so that list head is always one of the highest priority
    // locks.
    #[cfg(feature = "raii-locks")]
    ceiling_locks: PinProtected<LinkedList<RawCeilingLock, LockListTag>, CorePreemptLock>,

    // List of inheritance locks which this thread is the current owner of. Ordered in no particular
    // order.
    #[cfg(feature = "priority-inheritance")]
    inheritance_locks:
        PinProtected<LinkedList<CoreInheritanceLock, InheritanceLockListTag>, CorePreemptLock>,

    // Thread state that tells in which queue the thread currently is
    //  Stopped: Not in any queue
    //  Ready: In ready queue
    //  Running: Currently running, not in any queue
    //  Blocked: In blocked queue
    state: LockedCell<ThreadExecutionState, CorePreemptLock>,

    // Intrusive linked list entry for inserting the thread into the ready or blocked queue
    #[cfg(feature = "multithreading")]
    pub exec_queue_link: Node<Self, ExecStateTag>,

    #[cfg(feature = "multithreading")]
    pub wait_entry: WaitQueueEntry,
    #[cfg(feature = "multithreading")]
    pub timer: KernelTimer<Self>,

    pub pending_work: PendingWorkEntry<Self>,

    // Holds reference to the wait queue that the thread is waiting on, if any.
    #[cfg(feature = "multithreading")]
    wait_queue: LockedCell<Option<WaitQueueHandle>, CorePreemptLock>,

    // Set by the timer-fire wake path when a deadlined wait expired
    // without a notifier reaching it. Read and cleared by
    // `Scheduler::take_last_wait_timed_out` after the syscall returns.
    #[cfg(feature = "multithreading")]
    wait_timed_out: LockedCell<bool, CorePreemptLock>,

    // Deadline the next drain-driven block will arm. Written by the
    // commit site inside `Protected::with_barrier_until` and consumed
    // (reset to `None`) by `Scheduler::block_current`. `None` means
    // "block without a timer."
    #[cfg(feature = "multithreading")]
    pending_block_deadline: LockedCell<Option<Instant>, CorePreemptLock>,

    // Event system fields
    pub pending_events: AtomicEvents,
    #[cfg(feature = "multithreading")]
    pub current_wait_events: AtomicPtr<WaitEvents>,

    // CPU ticks, charged at the interrupt boundaries of the owning core
    // (`kernel::execution_time`), outside the preempt lock. Owned by the
    // thread's core, read by any.
    #[cfg(feature = "execution-time")]
    pub(crate) execution_time: CoreOwnedU64,

    // Monitor configuration, set by the builder; `None` without one.
    #[cfg(feature = "execution-time-monitor")]
    pub monitor: Option<ExecutionTimeMonitor>,
    // Monitor state, under the owning core's preempt lock.
    #[cfg(feature = "execution-time-monitor")]
    monitor_state: LockedCell<MonitorState, CorePreemptLock>,

    pub local_storage: LocalStorage,

    /// The thread executor that [`LocalExecutor`](crate::local::LocalExecutor)
    /// resolves in this thread's context; null for none. Written once, by
    /// `set_executor` on this thread; read on it. `Relaxed` suffices: the
    /// writer and the readers are this thread.
    executor: AtomicPtr<RawExecutor>,

    /// Thread context holds the KHAL defined thread information such as
    /// trap frame on embedded targets, or pthreads thread in simulator.
    /// The context is initialized when the thread is started.
    pub context: MaybeUninit<hal::Context>,
}

impl RawThread {
    /// Bits passed via `PendingWorkHandler::complete(ops)` to dispatch a
    /// deferred thread operation. Bits are interpreted exclusively by
    /// [`PendingWorkHandler for RawThread`] — they share no namespace with
    /// other handlers' op masks.
    #[cfg(feature = "multithreading")]
    pub(crate) const OP_RESUME: u32 = 1 << 0;
    #[cfg(feature = "multithreading")]
    pub(crate) const OP_WAKEUP: u32 = 1 << 1;
    #[cfg(feature = "multithreading")]
    pub(crate) const OP_START: u32 = 1 << 3;
    #[cfg(feature = "multithreading")]
    pub(crate) const OP_CHECK_EVENTS: u32 = 1 << 4;
    #[cfg(feature = "multithreading")]
    pub(crate) const OP_REINSERT_WAIT_QUEUE: u32 = 1 << 5;

    pub(crate) const fn new(
        name: &'static str,
        base_priority: Priority,
        core: crate::kernel::hal::CoreId,
        main_fn: *const (),
    ) -> RawThread {
        RawThread {
            thread_id: INVALID_THREAD_ID,
            state: LockedCell::new(ThreadExecutionState::Created),
            name,
            base_priority,
            core,
            nesting_lock_priority: LockedCell::new(PriorityOpt::none()),
            #[cfg(feature = "track-locks")]
            lock_tracker: crate::kernel::lock_tracking::LockTracker::new(),
            #[cfg(feature = "priority-inheritance")]
            inherited_priority: LockedCell::new(PriorityOpt::none()),
            priority: LockedCell::new(base_priority),
            main_fn,
            stack: MaybeUninit::uninit(),
            #[cfg(feature = "raii-locks")]
            ceiling_locks: PinProtected::new(LinkedList::new()),
            #[cfg(feature = "priority-inheritance")]
            inheritance_locks: PinProtected::new(LinkedList::new()),
            #[cfg(feature = "multithreading")]
            exec_queue_link: Node::new(),
            #[cfg(feature = "multithreading")]
            wait_entry: WaitQueueEntry::new(),
            #[cfg(feature = "multithreading")]
            timer: KernelTimer::new(core),
            pending_work: PendingWorkEntry::new(),
            #[cfg(feature = "multithreading")]
            wait_queue: LockedCell::new(None),
            #[cfg(feature = "multithreading")]
            wait_timed_out: LockedCell::new(false),
            #[cfg(feature = "multithreading")]
            pending_block_deadline: LockedCell::new(None),
            pending_events: AtomicEvents::new(0),
            #[cfg(feature = "multithreading")]
            current_wait_events: AtomicPtr::new(ptr::null_mut()),
            #[cfg(feature = "execution-time")]
            execution_time: CoreOwnedU64::new(0),
            #[cfg(feature = "execution-time-monitor")]
            monitor: None,
            #[cfg(feature = "execution-time-monitor")]
            monitor_state: LockedCell::new(MonitorState::new()),
            local_storage: LocalStorage::new(),
            executor: AtomicPtr::new(core::ptr::null_mut()),
            context: MaybeUninit::uninit(),
        }
    }

    pub unsafe fn init_at(this: *mut Self) {
        unsafe {
            #[cfg(feature = "multithreading")]
            (*this).wait_entry.init_for::<Self>(this);
            // Bind the pending-work entry's receiver. The scheduler may
            // dispatch via this entry from any core (cross-core start
            // posts onto the target's deferred-work queue); binding
            // here ensures `RawPendingWorkEntry::complete` finds a
            // receiver before any such dispatch is possible.
            (*this)
                .pending_work
                .set_receiver(core::pin::Pin::new_unchecked(&*this));
        }
    }
}

// Effective per-thread CPU clock.
#[cfg(feature = "execution-time")]
impl RawThread {
    /// This thread's CPU clock, the in-progress run-slice included when it is
    /// the calling core's running thread.
    pub(crate) fn effective_execution_time(&self) -> Duration {
        if !crate::interrupt::in_interrupt() && core::ptr::eq(self, Scheduler::current_thread_raw())
        {
            crate::kernel::execution_time::current_thread_clock(&self.execution_time).0
        } else {
            Duration::from_ticks(self.execution_time.load())
        }
    }
}

// Execution-time monitor restart/cancel/reset.
#[cfg(feature = "execution-time-monitor")]
impl RawThread {
    /// Close the open window into `wcet` and open a new one at the current
    /// clock.
    pub(crate) fn restart_monitor(self: Pin<&'static Self>) {
        self.run_monitor_op(MonitorOp::Restart);
    }

    /// Close the open window into `wcet`.
    pub(crate) fn cancel_monitor(self: Pin<&'static Self>) {
        self.run_monitor_op(MonitorOp::Cancel);
    }

    /// Clear `wcet`.
    pub(crate) fn reset_monitor_wcet(self: Pin<&'static Self>) {
        self.run_monitor_op(MonitorOp::ResetWcet);
    }

    /// Observed worst-case execution time across completed windows. Raises
    /// `WrongCore` unless `pkey` is this thread's core's.
    pub(crate) fn monitor_wcet(&self, pkey: CorePreemptLockKey<'_>) -> Duration {
        self.monitor_state(pkey).wcet
    }

    /// The monitor's window and worst case. Raises `WrongCore` unless
    /// `pkey` is this thread's core's.
    pub(crate) fn monitor_state(&self, pkey: CorePreemptLockKey<'_>) -> MonitorState {
        pkey.check_core(self.core);
        self.monitor_state.get(pkey)
    }

    /// Replace the monitor's window and worst case. Raises `WrongCore`
    /// unless `pkey` is this thread's core's.
    pub(crate) fn set_monitor_state(&self, pkey: CorePreemptLockKey<'_>, state: MonitorState) {
        pkey.check_core(self.core);
        self.monitor_state.set(pkey, state);
    }

    /// Apply `op` under the preempt lock and re-aim the alarm. Thread context
    /// on the owning core: raises `WrongCore` from another core and
    /// `NotInThread` from an interrupt handler.
    #[inline(never)]
    fn run_monitor_op(self: Pin<&'static Self>, op: MonitorOp) {
        hal::check_core(self.core);
        CorePreemptLock::with(|pkey| {
            let now = self.effective_execution_time();
            let mut state = self.monitor_state(pkey);
            match op {
                MonitorOp::Restart => {
                    if let Some(window) = state.window {
                        state.wcet = state.wcet.max(now.saturating_sub(window.start));
                    }
                    state.window = Some(MonitorWindow {
                        start: now,
                        fired: false,
                    });
                }
                MonitorOp::Cancel => {
                    if let Some(window) = state.window {
                        state.wcet = state.wcet.max(now.saturating_sub(window.start));
                    }
                    state.window = None;
                }
                MonitorOp::ResetWcet => {
                    state.wcet = Duration::ZERO;
                }
            }
            self.set_monitor_state(pkey, state);
            Scheduler::reprogram_alarm_local(pkey);
        });
    }
}

// Thread lifecycle, wait-queue, and wakeup-timer methods.
#[cfg(feature = "multithreading")]
impl RawThread {
    /// Set the wakeup deadline for this thread's timer. Pass `None` to
    /// disable. The expiration handler is the thread's
    /// [`KernelTimerHandler`] impl.
    pub(crate) fn set_wakeup_deadline(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'_>,
        scheduler: Pin<&mut RawScheduler>,
        deadline: Option<Instant>,
    ) {
        self.get_timer().arm(pkey, scheduler, self, deadline);
    }

    pub(crate) fn get_timer(self: Pin<&Self>) -> Pin<&KernelTimer<Self>> {
        unsafe { self.map_unchecked(|t| &t.timer) }
    }

    pub(crate) fn get_wait_entry(self: Pin<&Self>) -> Pin<&WaitQueueEntry> {
        unsafe { self.map_unchecked(|t| &t.wait_entry) }
    }

    pub(crate) fn get_pending_work(self: Pin<&Self>) -> Pin<&RawPendingWorkEntry> {
        let typed: Pin<&PendingWorkEntry<Self>> =
            unsafe { self.map_unchecked(|t| &t.pending_work) };
        typed.raw()
    }

    /// Post `op` to the deferred-work queue belonging to this thread's
    /// core. Same-core posts ride the next preempt-lock release; remote
    /// posts ping the target's service call automatically.
    pub(crate) fn schedule_deferred_op(self: Pin<&Self>, op: u32) {
        Scheduler::schedule_deferred_operation_on(self.core, self.get_pending_work(), op);
    }

    /// Move the thread from `Created` to `Started` and make it runnable
    /// on its core. Raises `KernelPanic::ThreadAlreadyStarted` on a second
    /// call from the thread's core.
    ///
    /// # Safety
    /// The thread must be attached: its context and stack initialized.
    pub unsafe fn start(&'static self) {
        let thread = Pin::static_ref(self);
        if self.core == CoreId::current() {
            // Same-core path: the transition under the owning core's
            // preempt lock, as every later one; then make the thread
            // runnable through this core's scheduler.
            CorePreemptLock::with(|pkey| thread.mark_started(pkey));
            crate::println!("Starting thread {}", thread.name);
            crate::kernel::tracing::thread_new(thread.as_thread_ref());
            Scheduler::resume_thread(thread);
        } else {
            // Cross-core path: post a START op onto the target core's
            // deferred-work queue and ping its service call. The
            // target's drain makes the transition under its own lock
            // and runs `Scheduler::resume_thread(self)`.
            thread.schedule_deferred_op(Self::OP_START);
        }
    }

    /// `Created` to `Started`; raises `KernelPanic::ThreadAlreadyStarted`
    /// from any other state. `pkey` is the
    /// owning core's, which orders the write against a resume through a
    /// [`ThreadRef`] taken before the start.
    fn mark_started(self: Pin<&Self>, pkey: CorePreemptLockKey<'_>) {
        if self.state(pkey) != ThreadExecutionState::Created {
            kernel_panic(&KernelPanic::ThreadAlreadyStarted);
        }
        self.set_state(pkey, ThreadExecutionState::Started);
    }

    /// The thread's execution state. Raises `WrongCore` unless `pkey` is
    /// this thread's core's.
    pub(crate) fn state(&self, pkey: CorePreemptLockKey<'_>) -> ThreadExecutionState {
        pkey.check_core(self.core);
        self.state.get(pkey)
    }

    /// Move the thread to `state`. Raises `WrongCore` unless `pkey` is
    /// this thread's core's.
    pub(crate) fn set_state(&self, pkey: CorePreemptLockKey<'_>, state: ThreadExecutionState) {
        pkey.check_core(self.core);
        self.state.set(pkey, state);
    }
}

// SAFETY: the fields written after `init` are atomics, and locked cells
// and protected lists keyed by the preempt lock of `core`. Those cells
// are private, and every method that reaches one with a key checks the
// key against `core`; `set_state_exclusive` writes through `&mut self`,
// and `fault_snapshot` reads on the fault path of `core`. The rest are
// written through the builder's claim before any reference exists, and
// read afterwards.
unsafe impl Send for RawThread {}
unsafe impl Sync for RawThread {}

impl RawThread {
    #[allow(dead_code)]
    pub fn get_info(&self, pkey: CorePreemptLockKey<'_>) -> ThreadInfo {
        pkey.check_core(self.core);
        let stack_addr = unsafe { self.stack.assume_init_ref() }.bottom_ptr() as *const ();
        let stack_size = unsafe { self.stack.assume_init_ref() }.alloc_size();
        ThreadInfo {
            name: self.name,
            state: self.state.get(pkey),
            base_priority: self.base_priority,
            core: self.core,
            stack_addr,
            stack_size,
            entry: self.main_fn,
        }
    }

    #[cfg(feature = "multithreading")]
    pub fn as_thread_ref(self: Pin<&'static Self>) -> ThreadRef {
        ThreadRef::new(self.get_ref())
    }

    // Pin projection of the owned ceiling-locks list.
    #[cfg(feature = "raii-locks")]
    fn ceiling_locks(
        self: Pin<&Self>,
    ) -> Pin<&PinProtected<LinkedList<RawCeilingLock, LockListTag>, CorePreemptLock>> {
        unsafe { Pin::map_unchecked(self, |s| &s.ceiling_locks) }
    }

    // Pin projection of the owned inheritance-locks list.
    #[cfg(feature = "priority-inheritance")]
    fn inheritance_locks(
        self: Pin<&Self>,
    ) -> Pin<&PinProtected<LinkedList<CoreInheritanceLock, InheritanceLockListTag>, CorePreemptLock>>
    {
        unsafe { Pin::map_unchecked(self, |s| &s.inheritance_locks) }
    }

    #[cfg(feature = "raii-locks")]
    pub(crate) unsafe fn ceiling_lock_acquired<'key>(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'key>,
        lock: Pin<&RawCeilingLock>,
    ) {
        pkey.check_core(self.core);
        debug_assert_eq!(
            lock.core, self.core,
            "ceiling lock and thread on different cores"
        );
        // Add lock to thread's owned ceiling locks list (ordered by priority)
        let ceiling_priority = lock.ceiling_priority;
        self.ceiling_locks().with_key(pkey, |_, list| {
            list.insert_after(lock, |a| a.ceiling_priority > ceiling_priority);
        });

        self.update_priority(pkey);
    }

    #[cfg(feature = "raii-locks")]
    pub(crate) unsafe fn ceiling_lock_released<'key>(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'key>,
        lock: Pin<&RawCeilingLock>,
    ) {
        pkey.check_core(self.core);
        debug_assert_eq!(
            lock.core, self.core,
            "ceiling lock and thread on different cores"
        );
        // Remove lock from thread's owned ceiling locks list
        self.ceiling_locks()
            .with_key(pkey, |_, list| list.remove(lock));

        self.update_priority(pkey);
    }

    #[cfg(feature = "priority-inheritance")]
    pub(crate) unsafe fn inheritance_lock_acquired<'key>(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'key>,
        lock: Pin<&CoreInheritanceLock>,
    ) {
        pkey.check_core(self.core);
        self.inheritance_locks().with_key(pkey, |_, list| {
            list.insert_after(lock, |_| false);
        });
    }

    #[cfg(feature = "priority-inheritance")]
    pub(crate) unsafe fn inheritance_lock_released<'key>(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'key>,
        lock: Pin<&CoreInheritanceLock>,
    ) {
        pkey.check_core(self.core);
        let became_empty = self.inheritance_locks().with_key(pkey, |_, mut list| {
            list.as_mut().remove(lock);
            list.as_ref().is_empty()
        });

        // When last inheritance lock is released, reset inherited priority
        // and reschedule if necessary. The priority recompute touches the
        // ceiling list and scalar fields, not the inheritance list, so it
        // must run after the `with_key` closure has released it.
        if became_empty {
            self.inherited_priority.set(pkey, PriorityOpt::none());
            if self.update_priority(pkey) {
                Scheduler::thread_priority_changed(pkey, self);
            }
        }
    }

    #[cfg(feature = "priority-inheritance")]
    pub(crate) fn inherit_priority<'key>(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'key>,
        priority: Priority,
    ) {
        pkey.check_core(self.core);
        // Inherited priority can only be increased, until the thread releases
        // all inheritance locks.
        self.inherited_priority.set(
            pkey,
            self.inherited_priority
                .get(pkey)
                .max(PriorityOpt::from(priority)),
        );

        if self.update_priority(pkey) {
            Scheduler::thread_priority_changed(pkey, self);
        }
    }

    /// The highest ceiling the thread holds: of its open nesting section
    /// and of every scoped ceiling lock it owns. `None` with neither.
    pub(crate) fn held_ceiling<'key>(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'key>,
    ) -> PriorityOpt {
        pkey.check_core(self.core);
        let held = self.nesting_lock_priority.get(pkey);

        #[cfg(feature = "raii-locks")]
        let held = {
            let scoped =
                self.ceiling_locks()
                    .with_key(pkey, |_, list| match list.as_ref().head() {
                        Some(head) => PriorityOpt::from(head.ceiling_priority),
                        None => PriorityOpt::none(),
                    });
            held.max(scoped)
        };

        held
    }

    /// Whether the thread currently owns any inheritance lock. Used to
    /// reject acquiring a ceiling lock while priority inheritance is in
    /// play (the two protocols may not be combined — see
    /// [`RuntimeError::CeilingLockUnderInheritance`]).
    #[cfg(feature = "priority-inheritance")]
    pub(crate) fn holds_inheritance_lock<'key>(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'key>,
    ) -> bool {
        pkey.check_core(self.core);
        self.inheritance_locks()
            .with_key(pkey, |_, list| list.as_ref().head().is_some())
    }

    /// Thread priority
    ///
    /// A thread can temporary boost its priority by acquiring locks. If a thread
    /// owns any locks, the highest owned lock priority will be returned; otherwise,
    /// returns the thread base priority.
    pub(crate) fn priority(&self, pkey: CorePreemptLockKey<'_>) -> Priority {
        pkey.check_core(self.core);
        self.priority.get(pkey)
    }

    /// Move the thread to `state` through an exclusive borrow, which
    /// excludes every other access without the preempt lock.
    pub(crate) fn set_state_exclusive(&mut self, state: ThreadExecutionState) {
        *self.state.get_mut() = state;
    }

    /// The active priority and the state, read without the preempt lock,
    /// for the fault path, which must not take it.
    ///
    /// # Safety
    /// The caller is the fault path on the thread's core, with the core's
    /// interrupts masked. The cells are written only on the thread's core,
    /// under its preempt lock or in its service call, and no writer runs
    /// while the fault path does, so the read races no write. An update
    /// the faulting context began under the preempt lock may be half
    /// applied: the two values need not match each other.
    pub(crate) unsafe fn fault_snapshot(&self) -> (Priority, ThreadExecutionState) {
        // SAFETY: the caller's guarantee.
        unsafe { (*self.priority.as_ptr(), *self.state.as_ptr()) }
    }

    /// The highest ceiling of the nesting lock sections the thread holds,
    /// read without the preempt lock for the fault path.
    ///
    /// # Safety
    /// As [`fault_snapshot`](Self::fault_snapshot).
    #[cfg(not(feature = "track-locks"))]
    pub(crate) unsafe fn fault_nesting_lock_priority(&self) -> PriorityOpt {
        // SAFETY: the caller's guarantee.
        unsafe { *self.nesting_lock_priority.as_ptr() }
    }

    /// The scoped ceiling locks the thread holds, by descending ceiling,
    /// read without the preempt lock for the fault path.
    ///
    /// # Safety
    /// As [`fault_snapshot`](Self::fault_snapshot).
    #[cfg(feature = "raii-locks")]
    pub(crate) unsafe fn fault_ceiling_locks(
        &self,
    ) -> Pin<&LinkedList<RawCeilingLock, LockListTag>> {
        // SAFETY: the caller's guarantee; the list is a field of the
        // pinned thread and never moves.
        unsafe { Pin::new_unchecked(&*self.ceiling_locks.as_ptr()) }
    }

    /// The inheritance locks the thread holds, read without the preempt
    /// lock for the fault path.
    ///
    /// # Safety
    /// As [`fault_snapshot`](Self::fault_snapshot).
    #[cfg(feature = "priority-inheritance")]
    pub(crate) unsafe fn fault_inheritance_locks(
        &self,
    ) -> Pin<&LinkedList<CoreInheritanceLock, InheritanceLockListTag>> {
        // SAFETY: the caller's guarantee; the list is a field of the
        // pinned thread and never moves.
        unsafe { Pin::new_unchecked(&*self.inheritance_locks.as_ptr()) }
    }

    /// Effective priority for wait-queue ordering: the priority the
    /// thread will have while it waits. Excludes the closure-scoped
    /// nesting-lock boost — the wait is armed from inside an `L::with`
    /// closure whose ceiling boost is released before the block
    /// commits, so it must not order the queue (it would make every
    /// new waiter sort ahead of the already-blocked ones).
    #[cfg(feature = "multithreading")]
    pub(crate) fn waiting_priority<'key>(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'key>,
    ) -> Priority {
        pkey.check_core(self.core);
        #[cfg(feature = "raii-locks")]
        let scoped = self
            .ceiling_locks()
            .with_key(pkey, |_, list| match list.as_ref().head() {
                Some(head) => PriorityOpt::from(head.ceiling_priority),
                None => PriorityOpt::none(),
            });
        #[cfg(not(feature = "raii-locks"))]
        let scoped = PriorityOpt::none();
        let p = self.base_priority.max_valid(scoped);
        #[cfg(feature = "priority-inheritance")]
        let p = p.max_valid(self.inherited_priority.get(pkey));
        p
    }

    fn update_priority<'key>(self: Pin<&Self>, pkey: CorePreemptLockKey<'key>) -> bool {
        pkey.check_core(self.core);
        let lock_priority = self.held_ceiling(pkey);

        let new_priority = self.base_priority.max_valid(lock_priority);
        #[cfg(feature = "priority-inheritance")]
        let new_priority = new_priority.max_valid(self.inherited_priority.get(pkey));

        let old_priority = self.priority.replace(pkey, new_priority);
        old_priority != new_priority
    }

    pub(crate) fn raise_nesting_lock_priority<'key>(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'key>,
        new_priority: Priority,
    ) -> PriorityOpt {
        pkey.check_core(self.core);
        let old_priority = self.nesting_lock_priority.get(pkey);

        // Priorities can only be increased.
        if old_priority > PriorityOpt::from(new_priority) {
            crate::runtime_error!(RuntimeError::CeilingBelowPriority);
        }

        let raised_priority = PriorityOpt::from(new_priority).max(old_priority);
        self.nesting_lock_priority.set(pkey, raised_priority);

        self.update_priority(pkey);
        old_priority
    }

    pub(crate) fn set_nesting_lock_priority<'key>(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'key>,
        new_priority: PriorityOpt,
    ) {
        pkey.check_core(self.core);
        self.nesting_lock_priority.set(pkey, new_priority);
        self.update_priority(pkey);
    }
}

#[cfg(feature = "multithreading")]
impl RawThread {
    /// Make this thread runnable: the wake path for blocked threads
    /// (the `WaitQueueEntryHandler::on_resume` callback) and for a
    /// freshly-started thread (`start` → `Scheduler::resume_thread`).
    pub(crate) fn resume(&'static self) {
        Scheduler::resume_thread(Pin::static_ref(self));
    }

    /// Set `wait_queue` to `handle`. The caller must have already
    /// enqueued this thread on the wait queue referenced by `handle`;
    /// the commit then fires via
    /// `Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT)`.
    pub(crate) fn arm_wait(&self, pkey: CorePreemptLockKey<'_>, handle: WaitQueueHandle) {
        pkey.check_core(self.core);
        self.wait_queue.set(pkey, Some(handle));
    }

    /// Clear `wait_queue`. Used by the scheduler wake paths after a
    /// successful `try_remove` on the handle returned by `arm_wait`.
    pub(crate) fn disarm_wait(&self, pkey: CorePreemptLockKey<'_>) {
        pkey.check_core(self.core);
        self.wait_queue.set(pkey, None);
    }

    /// The wait queue the thread is armed on, if any. Raises `WrongCore`
    /// unless `pkey` is this thread's core's.
    pub(crate) fn wait_queue(&self, pkey: CorePreemptLockKey<'_>) -> Option<WaitQueueHandle> {
        pkey.check_core(self.core);
        self.wait_queue.get(pkey)
    }

    /// Set the per-thread "wait timed out" flag. Called from the
    /// timer-fire wake path and from `wait_current_thread_until` to
    /// reset before the suspend.
    pub(crate) fn set_wait_timed_out(&self, pkey: CorePreemptLockKey<'_>, value: bool) {
        pkey.check_core(self.core);
        self.wait_timed_out.set(pkey, value);
    }

    /// Read and clear the per-thread "wait timed out" flag.
    pub(crate) fn take_wait_timed_out(&self, pkey: CorePreemptLockKey<'_>) -> bool {
        pkey.check_core(self.core);
        self.wait_timed_out.replace(pkey, false)
    }

    /// Set the deadline for the next drain-driven block. Pass `None`
    /// to mean "no timer."
    pub(crate) fn set_pending_block_deadline(
        &self,
        pkey: CorePreemptLockKey<'_>,
        deadline: Option<Instant>,
    ) {
        pkey.check_core(self.core);
        self.pending_block_deadline.set(pkey, deadline);
    }

    /// Read the pending-block deadline and reset to `None` so the
    /// no-deadline path doesn't have to write the cell between
    /// commits.
    pub(crate) fn take_pending_block_deadline(
        &self,
        pkey: CorePreemptLockKey<'_>,
    ) -> Option<Instant> {
        pkey.check_core(self.core);
        self.pending_block_deadline.replace(pkey, None)
    }
}

impl RawThread {
    pub fn send_events(&'static self, events: Events) {
        // Update pending events mask. The atomic OR is cross-core safe;
        // the target reads it under its own preempt lock during dispatch.
        self.pending_events.fetch_or(events, Ordering::SeqCst);

        // Without multithreading no thread ever blocks on its own events (event
        // handlers are the delivery target), so there is nothing to wake.
        #[cfg(feature = "multithreading")]
        {
            let this = Pin::static_ref(self);
            if self.core != CoreId::current() {
                // Foreign-core target: hand the resume decision to the
                // owning core. The handler will re-read `pending_events`
                // and `current_wait_events`, which may have changed since
                // this post, so we don't act on the snapshot we just took.
                this.schedule_deferred_op(Self::OP_CHECK_EVENTS);
                return;
            }

            // A wait published after this read finds the events in its
            // syscall: it publishes before it reads them, and the OR
            // above precedes this read, both `SeqCst`.
            if !self.current_wait_events.load(Ordering::SeqCst).is_null() {
                Scheduler::check_thread_events(this);
            }
        }
    }

    /// Resume the thread when its pending events satisfy the wait it has
    /// published. `pkey` is the thread's core's, so the thread does not
    /// run between the read of its wait and the resume. `Err` while the
    /// thread's wait queue is held; the caller retries.
    #[cfg(feature = "multithreading")]
    pub(crate) fn check_events(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'_>,
        sched: Pin<&mut RawScheduler>,
    ) -> Result<(), ()> {
        pkey.check_core(self.core);
        let pending = self.pending_events.load(Ordering::SeqCst);
        let wait_events_ptr = self.current_wait_events.load(Ordering::SeqCst);
        if wait_events_ptr.is_null() {
            return Ok(());
        }
        // SAFETY: the thread publishes the pointer in its wait syscall and
        // clears it in `finalize_wait` before the `WaitEvents` leaves its
        // frame. `pkey` holds the preempt lock of the thread's core, so
        // the thread does not run and is still inside that interval.
        let wait_events = unsafe { &*wait_events_ptr };
        if wait_events.should_resume(pending) {
            sched.try_resume_thread(pkey, self)
        } else {
            Ok(())
        }
    }

    pub fn peek_pending_events(&self) -> Events {
        self.pending_events.load(Ordering::SeqCst)
    }

    #[allow(dead_code)]
    pub fn local_storage(&self) -> &LocalStorage {
        &self.local_storage
    }

    /// Make `executor` the one that `LocalExecutor` resolves in this
    /// thread's context. Raises `RuntimeError::ThreadExecutorAlreadySet`
    /// if the thread has one already.
    ///
    /// # Safety
    /// `executor` polls on this thread, which is the calling one.
    #[cfg_attr(not(feature = "multithreading"), allow(dead_code))]
    pub(crate) unsafe fn set_executor(&self, executor: ExecutorHandle) {
        let raw = executor.raw() as *const RawExecutor as *mut RawExecutor;
        if self
            .executor
            .compare_exchange(
                core::ptr::null_mut(),
                raw,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_err()
        {
            crate::runtime_error!(RuntimeError::ThreadExecutorAlreadySet);
        }
    }

    /// The executor that `LocalExecutor` resolves in this thread's
    /// context, if `set_executor` installed one.
    pub(crate) fn executor(&self) -> Option<ExecutorHandle> {
        let raw = self.executor.load(Ordering::Relaxed);
        // SAFETY: `set_executor` stores null or the address of a bound
        // `&'static RawExecutor`.
        unsafe { raw.as_ref().map(|raw| ExecutorHandle::from_raw(raw)) }
    }
}

#[cfg(feature = "multithreading")]
impl WaitQueueEntryHandler for RawThread {
    fn on_resume(this: &'static Self) {
        this.resume();
    }
}

#[cfg(feature = "multithreading")]
impl KernelTimerHandler for RawThread {
    fn on_expire(
        this: Pin<&'static Self>,
        mut sched: Pin<&mut RawScheduler>,
        pkey: CorePreemptLockKey<'_>,
    ) {
        if sched.as_mut().try_wakeup_thread(pkey, this).is_err() {
            // Wait-list lock unavailable; route through the work queue.
            // try_resume_thread clears OP_WAKEUP from the pending mask
            // if it wakes the thread before the drain runs, so a stale
            // deferred wakeup never fires against a newer wait.
            this.schedule_deferred_op(RawThread::OP_WAKEUP);
        }
    }
}

impl PendingWorkHandler for RawThread {
    #[cfg_attr(not(feature = "multithreading"), allow(unused_mut, unused_variables))]
    fn complete(
        this: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'_>,
        mut sched: Pin<&mut RawScheduler>,
        ops: u32,
    ) -> bool {
        // Without multithreading there are no thread ops to dispatch (the idle
        // thread is never started, woken, suspended, or wait-queued).
        #[cfg(not(feature = "multithreading"))]
        {
            let _ = (this, pkey, sched, ops);
            true
        }
        // The work-queue drain already holds this core's preempt lock,
        // so we drive the internal `RawScheduler` methods directly.
        // Each `try_*` call reports back if the ceiling blocked the
        // op; we collect those bits and tell the drain to re-queue.
        #[cfg(feature = "multithreading")]
        {
            let mut retry: u32 = 0;

            if ops & Self::OP_START != 0 {
                // A retried op finds the thread `Started` already.
                if this.state(pkey) == ThreadExecutionState::Created {
                    this.mark_started(pkey);
                    crate::kernel::tracing::thread_new(this.as_thread_ref());
                }
                if sched.as_mut().try_resume_thread(pkey, this).is_err() {
                    retry |= Self::OP_START;
                }
            }
            if ops & Self::OP_RESUME != 0 {
                if sched.as_mut().try_resume_thread(pkey, this).is_err() {
                    retry |= Self::OP_RESUME;
                }
            }
            if ops & Self::OP_WAKEUP != 0 {
                if sched.as_mut().try_wakeup_thread(pkey, this).is_err() {
                    retry |= Self::OP_WAKEUP;
                }
            }
            if ops & Self::OP_CHECK_EVENTS != 0 {
                if this.check_events(pkey, sched.as_mut()).is_err() {
                    retry |= Self::OP_CHECK_EVENTS;
                }
            }
            if ops & Self::OP_REINSERT_WAIT_QUEUE != 0 {
                if let Some(handle) = this.wait_queue(pkey) {
                    let entry = this.get_wait_entry();
                    if unsafe { handle.try_reinsert(this.waiting_priority(pkey), entry) }.is_err() {
                        retry |= Self::OP_REINSERT_WAIT_QUEUE;
                    }
                }
            }

            if retry != 0 {
                this.get_pending_work().set_pending(retry);
                false
            } else {
                true
            }
        }
    }
}

impl EventReceiver for RawThread {
    fn send_events(&'static self, events: Events) {
        Self::send_events(self, events)
    }
    fn has_pending_events(&self) -> bool {
        self.peek_pending_events() != 0
    }
    fn base_priority(&self) -> Priority {
        self.base_priority
    }
}

#[cfg(feature = "multithreading")]
impl_linked!(exec_queue_link, RawThread, ExecStateTag);
