//! Kernel timer infrastructure.
//!
//! A timer is a deadline paired with an expiration callback. Armed
//! timers live in [`TimerQueue`], a deadline-ordered intrusive list
//! owned by the scheduler. When the hardware alarm fires, the scheduler
//! walks the head of the queue and dispatches each expired entry's
//! callback under the preempt lock; arming or repositioning a timer
//! reprograms the alarm to the new earliest deadline.
//!
//! The module is layered:
//!
//! - [`RawKernelTimer`] is the type-erased queue node: a core, a
//!   preempt-lock-protected deadline, an immutable expiration callback,
//!   and an atomically-published receiver pointer. All scheduler-side
//!   handling operates on `RawKernelTimer`.
//!
//! - [`KernelTimer<H>`] is a typed wrapper that binds the expiration
//!   callback to a [`KernelTimerHandler`] impl. Dispatch is monomorphized
//!   over `H`, calling `H::on_expire` directly with a `Pin<&H>` receiver.
//!
//! - [`EventTimer`] is a concrete timer that sends a fixed [`Events`]
//!   set to an [`EventSender`] when its deadline elapses. Its `arm` and
//!   `cancel` methods are callable from any context on its core,
//!   including interrupts: updates are staged under the interrupt lock
//!   and committed under the preempt lock, either inline or via the
//!   deferred-work queue when the preempt lock is unavailable.
//!
//! Every queue is per-core: a timer is queued and dispatched by the
//! scheduler of its core, and rejects a preempt-lock key of any other
//! core with `WrongCore`.

use crate::cell::LockedCell;
use crate::events::{Events, sender::EventSender};
use crate::kernel::atomic_queue::{AtomicNode, AtomicQueue};
use crate::kernel::hal::{self, CoreId};
use crate::kernel::list::{LinkedList, LinkedListNode, LinkedListTag, Node, impl_linked};
use crate::kernel::scheduler::RawScheduler;
use crate::kernel::scheduler::work_queue::{
    PendingWorkEntry, PendingWorkHandler, RawPendingWorkEntry,
};
use crate::kernel::scheduler::{ExecStateTag, Scheduler};
use crate::priority::Priority;
use crate::sync::atomic::{AtomicPtr, Ordering};
use crate::sync::{CoreInterruptLock, CorePreemptLock, CorePreemptLockKey};
use crate::time::Instant;
use core::cell::Cell;
use core::marker::PhantomData;
use core::pin::Pin;

/// Marker tag for the intrusive list of armed [`RawKernelTimer`]s.
pub struct TimerQueueTag {}

impl LinkedListTag for TimerQueueTag {}

/// Deadline-ordered list of armed timers, owned by the scheduler.
pub type TimerQueue = LinkedList<RawKernelTimer, TimerQueueTag>;

/// Type-erased expiration callback signature stored in [`RawKernelTimer`].
/// The first argument is the receiver pointer published via
/// [`RawKernelTimer::set_receiver`].
pub type RawKernelTimerExpireCallback =
    fn(*const (), Pin<&mut RawScheduler>, CorePreemptLockKey<'_>);

/// Kernel-internal timer node.
///
/// `core` and `on_expire` are fixed at construction. `deadline` is
/// mutable under `core`'s preempt lock and holds the last value
/// written: `set_deadline` queues the node for `Some` and removes it
/// for `None`, and expiry removes it leaving the value in place, so
/// queue membership alone says whether the node is armed. `receiver`
/// is published lock-free via an atomic store.
pub struct RawKernelTimer {
    /// Core whose scheduler queues the node. Every erased key the node
    /// takes is checked against it.
    core: CoreId,
    deadline: LockedCell<Option<Instant>, CorePreemptLock>,
    on_expire: RawKernelTimerExpireCallback,
    receiver: AtomicPtr<()>,
    node: Node<Self, TimerQueueTag>,
}

impl RawKernelTimer {
    /// Construct a disarmed timer on `core` that dispatches through
    /// `on_expire`. `const` for placement in static storage.
    pub const fn with_callback(core: CoreId, on_expire: RawKernelTimerExpireCallback) -> Self {
        Self {
            core,
            deadline: LockedCell::new(None),
            on_expire,
            receiver: AtomicPtr::new(core::ptr::null_mut()),
            node: Node::new(),
        }
    }

    /// The core whose scheduler queues the node.
    pub fn core(&self) -> CoreId {
        self.core
    }

    /// The last deadline written; see the type's docs for when it arms
    /// the node. Raises `WrongCore` unless `pkey` is `core`'s.
    pub fn get_deadline(&self, pkey: CorePreemptLockKey<'_>) -> Option<Instant> {
        pkey.check_core(self.core);
        self.deadline.get(pkey)
    }

    pub fn is_armed(&self) -> bool {
        self.node.in_list()
    }

    /// Publish the receiver pointer with [`Ordering::Release`].
    /// Idempotent and lock-free.
    pub fn set_receiver(&self, receiver: *const ()) {
        self.receiver.store(receiver as *mut (), Ordering::Release);
    }

    /// Write `deadline` under the preempt lock and reposition the node
    /// in [`TimerQueue`]. Reprograms the hardware alarm. `None` removes
    /// the node from the queue. Raises `WrongCore` unless `pkey` is
    /// `core`'s.
    pub fn set_deadline(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'_>,
        mut scheduler: Pin<&mut RawScheduler>,
        deadline: Option<Instant>,
    ) {
        pkey.check_core(self.core);
        self.deadline.set(pkey, deadline);
        scheduler.as_mut().timer_reconfigured(pkey, self);
    }

    /// Dispatch through `on_expire` with the currently-published
    /// receiver, loaded with [`Ordering::Acquire`]. A `null` receiver
    /// returns without dispatching.
    ///
    /// # Safety
    ///
    /// The most recently published receiver must point to a live,
    /// pinned instance of the receiver type expected by `on_expire`.
    pub unsafe fn expire(&self, scheduler: Pin<&mut RawScheduler>, pkey: CorePreemptLockKey<'_>) {
        let receiver = self.receiver.load(Ordering::Acquire);
        if !receiver.is_null() {
            (self.on_expire)(receiver as *const (), scheduler, pkey);
        }
    }
}

impl_linked!(node, RawKernelTimer, TimerQueueTag);

/// Compile-time binding of a receiver type `Self` to a
/// [`KernelTimer<Self>`]'s expiration callback.
///
/// `on_expire` receives `Pin<&'static Self>`: armed timers are queue
/// nodes that the scheduler may dispatch arbitrarily later than `arm`
/// returns, so the receiver must outlive any arm.
pub trait KernelTimerHandler: Sized + 'static {
    fn on_expire(
        this: Pin<&'static Self>,
        sched: Pin<&mut RawScheduler>,
        pkey: CorePreemptLockKey<'_>,
    );
}

/// Typed wrapper over [`RawKernelTimer`] parameterized by a
/// [`KernelTimerHandler`] impl.
///
/// # Example
///
/// A periodic blink timer that re-arms itself on each expiration:
///
/// ```ignore
/// struct Blink {
///     timer: KernelTimer<Self>,
///     period: Duration,
/// }
///
/// impl Blink {
///     fn timer_pin(self: Pin<&Self>) -> Pin<&KernelTimer<Self>> {
///         unsafe { self.map_unchecked(|b| &b.timer) }
///     }
/// }
///
/// impl KernelTimerHandler for Blink {
///     fn on_expire(
///         this: Pin<&'static Self>,
///         sched: Pin<&mut RawScheduler>,
///         pkey: CorePreemptLockKey<'_>,
///     ) {
///         toggle_led();
///         let next = Instant::now() + this.period;
///         this.timer_pin().arm(pkey, sched, this, Some(next));
///     }
/// }
///
/// // From a context that holds the preempt lock, with `blink: Pin<&'static Blink>`:
/// blink.timer_pin().arm(pkey, sched, blink, Some(first_deadline));
/// ```
#[repr(transparent)]
pub struct KernelTimer<H: KernelTimerHandler> {
    raw: RawKernelTimer,
    _phantom: PhantomData<fn() -> H>,
}

/// Monomorphized adapter from [`RawKernelTimerExpireCallback`] to
/// [`KernelTimerHandler::on_expire`].
fn timer_trampoline<H: KernelTimerHandler>(
    receiver: *const (),
    sched: Pin<&mut RawScheduler>,
    pkey: CorePreemptLockKey<'_>,
) {
    // SAFETY: `receiver` was published by `KernelTimer::<H>::arm`, which
    // only accepts `Pin<&'static H>`.
    let this: Pin<&'static H> = unsafe { Pin::new_unchecked(&*(receiver as *const H)) };
    H::on_expire(this, sched, pkey);
}

impl<H: KernelTimerHandler> KernelTimer<H> {
    /// Construct a disarmed `KernelTimer<H>` on `core`.
    pub const fn new(core: CoreId) -> Self {
        Self {
            raw: RawKernelTimer::with_callback(core, timer_trampoline::<H>),
            _phantom: PhantomData,
        }
    }

    /// The core whose scheduler queues the timer.
    pub fn core(&self) -> CoreId {
        self.raw.core()
    }

    #[allow(dead_code)]
    pub fn get_deadline(&self, pkey: CorePreemptLockKey<'_>) -> Option<Instant> {
        self.raw.get_deadline(pkey)
    }

    pub fn is_armed(&self) -> bool {
        self.raw.is_armed()
    }

    /// Publish `owner` as the receiver and write `deadline`. `None`
    /// disarms. The receiver pointer is rewritten on every call.
    pub fn arm(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'_>,
        sched: Pin<&mut RawScheduler>,
        receiver: Pin<&'static H>,
        deadline: Option<Instant>,
    ) {
        self.raw_pin()
            .set_receiver(receiver.get_ref() as *const _ as *const ());
        self.raw_pin().set_deadline(pkey, sched, deadline);
    }

    /// Pin projection to the inner [`RawKernelTimer`].
    pub fn raw_pin(self: Pin<&Self>) -> Pin<&RawKernelTimer> {
        // SAFETY: structural pin projection; `raw` never moves out of the
        // pinned timer.
        unsafe { self.map_unchecked(|t| &t.raw) }
    }
}

/// Snapshot of an [`EventTimer`]'s armed configuration. Held in a
/// single cell so deadline and target update atomically. `None` means
/// disarmed.
#[derive(Copy, Clone)]
struct EventTimerConfig {
    deadline: Instant,
    sender: EventSender,
    events: Events,
}

/// Timer that delivers a fixed set of [`Events`] to an [`EventSender`]
/// when its deadline elapses.
///
/// `arm` and `cancel` may be called from any context on the timer's
/// core; a call from another core raises `WrongCore`. Changes are
/// staged in `pending` under the interrupt lock and applied to
/// `current` and the kernel timer atomically under the preempt lock,
/// either inline or via the deferred-work queue.
pub struct EventTimer {
    /// The kernel timer; its core is the one whose scheduler queues it
    /// and drains the deferred work.
    timer: KernelTimer<Self>,
    /// Live config read by [`KernelTimerHandler::on_expire`]. Updated
    /// under the preempt lock in lockstep with the kernel timer's
    /// deadline.
    current: LockedCell<Option<EventTimerConfig>, CorePreemptLock>,
    /// Staged config awaiting application under the preempt lock.
    pending: LockedCell<Option<EventTimerConfig>, CoreInterruptLock>,
    /// Work entry that requests deferred application when the preempt
    /// lock cannot be acquired inline.
    pending_work: PendingWorkEntry<Self>,
}

impl EventTimer {
    /// Bit passed to `PendingWorkHandler::complete(ops)` to commit a
    /// staged config from `pending` into `current` and reprogram the
    /// alarm. Interpreted only by [`PendingWorkHandler for EventTimer`].
    pub(crate) const OP_RECONFIGURE: u32 = 1 << 0;

    pub const fn new(core: CoreId) -> Self {
        Self {
            timer: KernelTimer::new(core),
            current: LockedCell::new(None),
            pending: LockedCell::new(None),
            pending_work: PendingWorkEntry::new(),
        }
    }

    fn get_timer(self: Pin<&Self>) -> Pin<&KernelTimer<EventTimer>> {
        // SAFETY: structural pin projection; `timer` never moves out of
        // the pinned event timer.
        unsafe { self.map_unchecked(|t| &t.timer) }
    }

    pub(crate) fn get_pending_work(self: Pin<&Self>) -> Pin<&RawPendingWorkEntry> {
        // SAFETY: as in `get_timer`.
        let typed: Pin<&PendingWorkEntry<EventTimer>> =
            unsafe { self.map_unchecked(|t| &t.pending_work) };
        typed.raw()
    }

    pub fn is_armed(&self) -> bool {
        self.timer.is_armed()
    }

    #[allow(dead_code)]
    pub(crate) fn get_deadline(&self, pkey: CorePreemptLockKey<'_>) -> Option<Instant> {
        self.timer.get_deadline(pkey)
    }

    /// Schedule `events` to be sent to `sender` at `deadline`. Replaces
    /// any prior arming; one for the same `deadline` leaves the timer's
    /// place in the kernel queue. Raises `WrongCore` from a core other
    /// than the timer's.
    pub fn arm(self: Pin<&'static Self>, deadline: Instant, sender: EventSender, events: Events) {
        hal::check_core(self.timer.core());
        self.set_pending(Some(EventTimerConfig {
            deadline,
            sender,
            events,
        }));
    }

    /// Disarm the timer. Raises `WrongCore` from a core other than the
    /// timer's.
    pub fn cancel(self: Pin<&'static Self>) {
        hal::check_core(self.timer.core());
        self.set_pending(None);
    }

    /// Stage `config` in `pending` under the interrupt lock and apply it
    /// through [`reconfigure`](Self::reconfigure) when the preempt lock
    /// is free; a held preempt lock defers the application to
    /// `OP_RECONFIGURE` on the deferred-work queue. Runs on the timer's
    /// core, so the calling core's scheduler is the timer's.
    fn set_pending(self: Pin<&'static Self>, config: Option<EventTimerConfig>) {
        CoreInterruptLock::with(|ikey| self.pending.set(ikey, config));
        if Scheduler::pin_instance()
            .raw_pin()
            .try_with_pin(|pkey, raw| self.reconfigure(pkey, raw))
            .is_err()
        {
            // An entry with no receiver is skipped by the drain.
            self.pending_work.set_receiver(self);
            Scheduler::instance()
                .deferred_work_queue
                .queue_work(self.get_pending_work(), Self::OP_RECONFIGURE);
        }
    }

    /// Read the staged `pending` config under the interrupt lock,
    /// mirror it to `current`, and update the kernel timer's deadline.
    /// All under the preempt lock so a concurrent firing observes the
    /// matching `(deadline, target)` pair. A node queued for the staged
    /// deadline keeps its place, and a disarmed node stays out for a
    /// staged `None`.
    fn reconfigure(
        self: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'_>,
        scheduler: Pin<&mut RawScheduler>,
    ) {
        let config = CoreInterruptLock::with(|ikey| self.pending.get(ikey));
        self.current.set(pkey, config);
        let deadline = config.map(|c| c.deadline);
        // Queue membership, not the deadline cell, says what the node
        // is armed for: expiry takes the node out and leaves the cell.
        let timer = self.get_timer();
        let armed_for = timer.is_armed().then(|| timer.get_deadline(pkey)).flatten();
        if armed_for == deadline {
            return;
        }
        timer.arm(pkey, scheduler, self, deadline);
    }
}

impl PendingWorkHandler for EventTimer {
    fn complete(
        this: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'_>,
        scheduler: Pin<&mut RawScheduler>,
        work: u32,
    ) -> bool {
        if work & Self::OP_RECONFIGURE != 0 {
            this.reconfigure(pkey, scheduler);
        }
        true
    }
}

impl KernelTimerHandler for EventTimer {
    fn on_expire(
        this: Pin<&'static Self>,
        _sched: Pin<&mut RawScheduler>,
        pkey: CorePreemptLockKey<'_>,
    ) {
        if let Some(config) = this.current.get(pkey) {
            config.sender.send_events(config.events);
        }
    }
}

// SAFETY: `current` and the kernel timer's node are under the preempt
// lock of the timer's core, and `pending` under its interrupt lock:
// `arm` and `cancel` check that core before staging, `get_deadline` and
// `set_deadline` check each key against it, and `reconfigure` and
// `on_expire` run under that core's preempt lock. The work entry is
// atomic.
unsafe impl Sync for EventTimer {}
unsafe impl Send for EventTimer {}

impl RawScheduler {
    /// Reposition `timer` in [`TimerQueue`] for the deadline written to
    /// it and reprogram the hardware alarm. Bounded by the armed timers
    /// ahead of the deadline.
    pub(crate) fn timer_reconfigured(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        timer: Pin<&RawKernelTimer>,
    ) {
        let deadline = timer.get_deadline(pkey);
        if timer.is_armed() {
            self.as_mut().timer_queue_mut().remove(timer);
        }
        if deadline.is_some() {
            self.as_mut()
                .timer_queue_mut()
                .insert_after(timer, |queue_timer| {
                    queue_timer.get_deadline(pkey) <= deadline
                });
        }
        self.as_ref().reprogram_alarm(pkey);
    }

    /// Dispatch an expired `timer`, unlinked from the queue by the
    /// caller. The callback pends any reschedule it needs.
    pub(crate) fn wakeup_timer(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        timer: Pin<&RawKernelTimer>,
    ) {
        // SAFETY: a receiver is published by `KernelTimer::arm` from a
        // `Pin<&'static H>`, so it is live and pinned.
        unsafe { timer.expire(self.as_mut(), pkey) };
    }
}
