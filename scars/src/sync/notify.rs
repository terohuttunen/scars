//! Wait queue with notify-one / notify-all wake semantics.
//!
//! Waiters call [`Notify::arm`] from inside a
//! [`Protected::with_barrier`](crate::sync::Protected::with_barrier) /
//! [`Protected::with_barrier_until`](crate::sync::Protected::with_barrier_until)
//! closure that shares the same `L`. Notifiers call
//! [`Notify::notify_one`] or [`Notify::notify_all`]; a notifier inside
//! a section of the same `L` passes its key to
//! [`Notify::notify_one_with_key`] or [`Notify::notify_all_with_key`],
//! which wake within that section. The highest-priority waiter is woken
//! first.
//!
//! For wait paths with no paired user data, [`Notify::wait`],
//! [`Notify::wait_until`], and [`Notify::async_wait`] block directly
//! on the notify.
//!
//! The wait queue holds one entry per waiter. A thread's entry lives in
//! its `RawThread`. A task's entry lives in the future that waits —
//! [`Notify::async_wait`], or a
//! [`Protected::async_with_barrier`](crate::sync::Protected::async_with_barrier)
//! whose closure named the notify with [`Notify::async_arm`] — so a
//! task waits on as many notifies as it has such futures live, and
//! `select`/`join` over them need nothing further. The future links
//! its entry from a poll, with the future pinned, under the same `L`
//! as the check that found nothing to take; it unlinks the entry under
//! `L` before the check runs again and when dropped, so the queue never
//! points into released storage. A wake pops the entry and resumes
//! the task, whose next poll finds the entry off the queue. A future
//! dropped between the pop and that poll passes the wake on to the
//! next queued waiter, so a `select` arm that loses after its wake
//! consumes nothing; a waiter woken this way after a `notify_all` finds
//! its condition unmet and re-arms. A task has no drain gate for a
//! notify delivered before it is queued, so
//! [`Notify::async_wait_with`] runs its `release` closure only after
//! the entry is linked.
//!
//! ```ignore
//! use scars::prelude::*;
//! use scars::sync::{CeilingLock, Notify, Protected, BarrierResult};
//!
//! const CEILING: Priority = Priority::thread(5);
//!
//! static DATA: Protected<u32, CeilingLock<CEILING>> = Protected::new(0);
//! static READY: Notify<CeilingLock<CEILING>> = Notify::new();
//!
//! // Waiter: block until DATA > 0, then consume one.
//! DATA.with_barrier(|key, d| {
//!     if *d > 0 {
//!         *d -= 1;
//!         BarrierResult::Done(())
//!     } else {
//!         BarrierResult::Wait(READY.arm(key))
//!     }
//! });
//!
//! // Notifier: increment and wake a waiter.
//! DATA.with(|key, d| {
//!     *d += 1;
//!     READY.notify_one_with_key(key);
//! });
//! ```

use crate::Priority;
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::scheduler::{ExecutionContext, RESCHEDULE_KIND_BLOCK_CURRENT, Scheduler};
use crate::kernel::wait_queue::{WaitQueue, WaitQueueEntry, WaitQueueHandle, WaitQueueVTable};
use crate::runtime_error;
use crate::sync::lock::preempt_lock::CorePreemptLockKey;
use crate::sync::protected::WaitMarker;
use crate::sync::{CorePreemptLock, NestingLock, PinProtected, TimedOut};
#[cfg(feature = "async")]
use crate::task::raw_task::RawTask;
#[cfg(feature = "async")]
use crate::task::task_and_executor;
use crate::time::Instant;
#[cfg(feature = "async")]
use core::future::poll_fn;
use core::marker::PhantomPinned;
use core::pin::Pin;
#[cfg(feature = "async")]
use core::pin::pin;
use pin_project::{pin_project, pinned_drop};

/// Wait queue with notify-one / notify-all wake semantics. See the
/// [module docs](self) for the integration patterns.
#[pin_project(PinnedDrop)]
pub struct Notify<L: NestingLock> {
    #[pin]
    wait_queue: PinProtected<WaitQueue, L>,

    /// Queued entries are intrusive: a waiting thread's `wait_queue`
    /// handle points at this `wait_queue`, and the entry's own back
    /// pointer points into it. The arming call returns while the waiter is still
    /// queued whenever a held lock defers the block, so no borrow spans
    /// the queued period and the `Notify` must not move for as long as
    /// it lives.
    #[pin]
    _pin: PhantomPinned,
}

impl<L: NestingLock> Notify<L> {
    /// Create an empty notify.
    pub const fn new() -> Notify<L> {
        Notify {
            wait_queue: PinProtected::new(WaitQueue::new()),
            _pin: PhantomPinned,
        }
    }

    /// Push the thread's wait entry into the wait queue and write its
    /// `wait_queue` handle. Caller commits the suspend.
    fn arm_current_thread(
        self: Pin<&Self>,
        key: L::Key<'_>,
        thread: Pin<&'static crate::thread::RawThread>,
    ) {
        let wait_queue = self.project_ref().wait_queue;
        wait_queue.with_key(key, |_, list: Pin<&mut WaitQueue>| {
            CorePreemptLock::with(|pkey| {
                let entry = thread.get_wait_entry();
                list.push_priority(thread.waiting_priority(pkey), entry);
                let handle = unsafe {
                    WaitQueueHandle::from_raw(
                        &self.get_ref().wait_queue as *const PinProtected<WaitQueue, L>
                            as *const (),
                        Self::VTABLE as *const _,
                    )
                };
                thread.arm_wait(pkey, handle);
            });
        });
    }

    /// Enqueue the current thread on this notify. The returned
    /// [`WaitMarker`] must be bubbled out of the enclosing
    /// [`Protected::with_barrier`](crate::sync::Protected::with_barrier) /
    /// [`Protected::with_barrier_until`](crate::sync::Protected::with_barrier_until)
    /// closure as `BarrierResult::Wait(marker)`; the barrier loop
    /// suspends the thread on commit. The thread wakes on
    /// [`notify_one`](Self::notify_one) or
    /// [`notify_all`](Self::notify_all). The marker carries `key`'s
    /// lifetime, so it does not leave the section `key` belongs to.
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::NotInThread`] in an interrupt
    /// handler.
    pub fn arm<'k>(&'static self, key: L::Key<'k>) -> WaitMarker<'k> {
        let thread = match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => t,
            ExecutionContext::Interrupt(_) => {
                runtime_error!(RuntimeError::NotInThread);
            }
        };
        Pin::static_ref(self).arm_current_thread(key, thread);
        WaitMarker::new()
    }

    /// Arm the current thread on this notify without committing the
    /// block. Used by composite primitives (the inheritance lock) that
    /// must arm inside another lock's closure and commit the block
    /// separately.
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::NotInThread`] in an interrupt
    /// handler.
    #[cfg(feature = "priority-inheritance")]
    pub(crate) fn arm_current(self: Pin<&Self>) {
        self.arm_current_after(|| {});
    }

    /// Run `release`, then arm the current thread on this notify, in
    /// one section of `L`, without committing the block. Every notifier
    /// takes `L`, so none runs between the two. Raises
    /// `NotInThread` in an interrupt handler.
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn arm_current_after(self: Pin<&Self>, release: impl FnOnce()) {
        let thread = match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => t,
            ExecutionContext::Interrupt(_) => {
                runtime_error!(RuntimeError::NotInThread);
            }
        };
        L::with(|key| {
            release();
            self.arm_current_thread(key, thread);
        });
    }

    /// Run `release` and arm the current thread, then suspend until
    /// [`notify_one`](Self::notify_one) / [`notify_all`](Self::notify_all)
    /// wakes it.
    ///
    /// `release` runs holding `L`, in the section that then queues the
    /// waiter, and must not block. A condvar passes `|| guard.unlock()`
    /// here: every notifier takes `L`, so no notification lands between
    /// the mutex's release and the arm, and the thread queues at the
    /// priority it waits at, without the mutex's ceiling or the boost
    /// the mutex's waiters gave it. A notify delivered between the
    /// section's end and the commit is absorbed by the drain gate
    /// (`block_current`). Committing the block outside the section also
    /// lets the lock's ceiling threshold drop before the drain runs.
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::NotInThread`] in an interrupt
    /// handler, [`RuntimeError::IdleThreadBlocked`] from the idle thread,
    /// and [`RuntimeError::BlockedUnderLock`] when, past the section, the
    /// thread holds the preempt lock or a ceiling lock, or runs with
    /// interrupts disabled: a ceiling `release` gives up is not held.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait_with(&'static self, release: impl FnOnce()) {
        Pin::static_ref(self).arm_current_after(release);
        Scheduler::check_may_block();
        Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
    }

    /// Like [`wait_with`](Self::wait_with), but bounded by `deadline`.
    /// Returns `Ok(())` on notifier wake or `Err(TimedOut)` if the
    /// deadline elapses first. Checks its caller as `wait_with` does.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait_until_with(
        &'static self,
        deadline: Instant,
        release: impl FnOnce(),
    ) -> Result<(), TimedOut> {
        Pin::static_ref(self).arm_current_after(release);
        Scheduler::check_may_block();
        Scheduler::set_current_pending_block_deadline(Some(deadline));
        Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
        Scheduler::take_last_wait_timed_out()
    }

    /// Block the current thread until [`notify_one`](Self::notify_one)
    /// or [`notify_all`](Self::notify_all) wakes it. For callers that
    /// pair this notify with user data, use [`arm`](Self::arm) inside
    /// [`Protected::with_barrier`](crate::sync::Protected::with_barrier)
    /// instead.
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::NotInThread`] in an interrupt
    /// handler, and [`RuntimeError::BlockedUnderLock`] as
    /// [`wait_with`](Self::wait_with) does.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait(&'static self) {
        self.wait_with(|| {});
    }

    /// Like [`wait`](Self::wait), but bounded by `deadline`. Returns
    /// `Ok(())` on notifier wake or `Err(TimedOut)` if the deadline
    /// elapses first.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait_until(&'static self, deadline: Instant) -> Result<(), TimedOut> {
        self.wait_until_with(deadline, || {})
    }

    /// Wake the highest-priority waiter, if any. No-op if no waiter
    /// is enqueued.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn notify_one(&'static self) {
        Pin::static_ref(self).notify_one_pinned()
    }

    /// [`notify_one`](Self::notify_one) inside a section of `L` the
    /// caller holds, which `key` witnesses. The wake opens no section of
    /// its own.
    pub fn notify_one_with_key(&'static self, key: L::Key<'_>) {
        Pin::static_ref(self).notify_one_pinned_with_key(key)
    }

    /// [`notify_one`](Self::notify_one) for a pinned, non-`'static`
    /// notify: the composite primitives reach their wait queue by pin
    /// projection rather than through a `'static` reference.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub(crate) fn notify_one_pinned(self: Pin<&Self>) {
        L::with(|key| self.notify_one_pinned_with_key(key))
    }

    /// [`notify_one_with_key`](Self::notify_one_with_key) for a pinned,
    /// non-`'static` notify; see
    /// [`notify_one_pinned`](Self::notify_one_pinned).
    pub(crate) fn notify_one_pinned_with_key(self: Pin<&Self>, key: L::Key<'_>) {
        let wait_queue = self.project_ref().wait_queue;
        wait_queue.with_key(key, |_, mut list| {
            if let Some(entry) = list.as_mut().pop_front() {
                entry.notify();
            }
        });
    }

    /// Wake every waiter currently enqueued.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn notify_all(&'static self) {
        L::with(|key| self.notify_all_with_key(key))
    }

    /// [`notify_all`](Self::notify_all) inside a section of `L` the
    /// caller holds, which `key` witnesses. The wake opens no section of
    /// its own.
    pub fn notify_all_with_key(&'static self, key: L::Key<'_>) {
        let wait_queue = Pin::static_ref(self).project_ref().wait_queue;
        wait_queue.with_key(key, |_, mut list| {
            while let Some(entry) = list.as_mut().pop_front() {
                entry.notify();
            }
        });
    }

    const VTABLE: &'static WaitQueueVTable = &WaitQueueVTable {
        try_remove: Self::vt_try_remove,
        try_reinsert: Self::vt_try_reinsert,
    };

    unsafe fn vt_try_remove(
        queue: *const (),
        _pkey: CorePreemptLockKey<'_>,
        entry: *const WaitQueueEntry,
    ) -> Result<bool, ()> {
        let entry = unsafe { Pin::new_unchecked(&*entry) };
        // Fast path: an unlinked entry was already popped by a
        // notifier; nothing to remove. The read is stable: the entry
        // is re-linked only by its own thread arming a new wait,
        // which cannot run while this core's preempt lock is held.
        // (The notifier calling `try_resume_thread` from inside its
        // own `notify_one` closure relies on this path — the wait
        // list is in use at that point.)
        if !entry.wait_queue_link.in_list() {
            return Ok(false);
        }
        // SAFETY: vtable is invoked only while the owning `Notify` is
        // alive; the queue pointer is therefore valid. The pin lift is
        // sound because arming requires a pinned `Notify`.
        let wait_queue =
            unsafe { Pin::new_unchecked(&*(queue as *const PinProtected<WaitQueue, L>)) };
        wait_queue
            .kernel_try_with(|_, mut list: Pin<&mut WaitQueue>| {
                // Re-check under `L`: a notifier may have popped the
                // entry between the fast-path read and this
                // acquisition.
                if entry.wait_queue_link.in_list() {
                    list.as_mut().remove(entry);
                    true
                } else {
                    false
                }
            })
            .map_err(|_| ())
    }

    unsafe fn vt_try_reinsert(
        queue: *const (),
        priority: Priority,
        entry: *const WaitQueueEntry,
    ) -> Result<(), ()> {
        let entry = unsafe { Pin::new_unchecked(&*entry) };
        // Fast path: as in `vt_try_remove`.
        if !entry.wait_queue_link.in_list() {
            return Ok(());
        }
        // SAFETY: as in `vt_try_remove`.
        let wait_queue =
            unsafe { Pin::new_unchecked(&*(queue as *const PinProtected<WaitQueue, L>)) };
        wait_queue
            .kernel_try_with(|_, list: Pin<&mut WaitQueue>| {
                // Re-check under `L`: a concurrent pop may have
                // unlinked the entry; reinserting it would corrupt
                // the queue.
                if entry.wait_queue_link.in_list() {
                    list.reinsert(priority, entry);
                }
            })
            .map_err(|_| ())
    }
}

// Task waits.
#[cfg(feature = "async")]
impl<L: NestingLock + 'static> Notify<L> {
    /// Task counterpart of [`arm`](Self::arm): name this notify as the
    /// one the enclosing
    /// [`Protected::async_with_barrier`](crate::sync::Protected::async_with_barrier)
    /// future parks on. Return the marker as `BarrierResult::Wait`.
    pub fn async_arm(&'static self) -> AsyncWaitMarker<L> {
        AsyncWaitMarker::new(self)
    }

    /// Queue `entry` at `priority`. `key` holds `L`.
    fn link_entry(&'static self, key: L::Key<'_>, entry: Pin<&WaitQueueEntry>, priority: Priority) {
        Pin::static_ref(&self.wait_queue).with_key(key, |_, mut list: Pin<&mut WaitQueue>| {
            list.as_mut().push_priority(priority, entry);
        });
    }

    /// Remove `entry` while it is still queued. `key` holds `L`.
    fn unlink_entry(&'static self, key: L::Key<'_>, entry: Pin<&WaitQueueEntry>) {
        Pin::static_ref(&self.wait_queue).with_key(key, |_, mut list: Pin<&mut WaitQueue>| {
            if entry.wait_queue_link.in_list() {
                list.as_mut().remove(entry);
            }
        });
    }

    /// Release a linked entry whose wake, if any, went unobserved:
    /// remove a queued `entry`, or, for one a notifier popped, pass the
    /// wake on to the next queued waiter. Acquires `L`.
    fn release_entry(&'static self, entry: Pin<&WaitQueueEntry>) {
        Pin::static_ref(&self.wait_queue).with(|_, mut list: Pin<&mut WaitQueue>| {
            if entry.wait_queue_link.in_list() {
                list.as_mut().remove(entry);
            } else if let Some(next) = list.as_mut().pop_front() {
                next.notify();
            }
        });
    }

    /// Park the current async task until
    /// [`notify_one`](Self::notify_one) or
    /// [`notify_all`](Self::notify_all) wakes it. The async
    /// counterpart of [`wait`](Self::wait). A poll with a waker other
    /// than a running task's, or outside a poll cycle of that task's
    /// executor, raises `WrongWaker`.
    pub async fn async_wait(&'static self) {
        self.async_wait_with(|| {}).await
    }

    /// Queue the current async task on this notify, run `release`
    /// outside `L`, then park until [`notify_one`](Self::notify_one) /
    /// [`notify_all`](Self::notify_all) wakes it. The async counterpart
    /// of [`wait_with`](Self::wait_with); a condvar passes
    /// `|| guard.unlock()` as `release`. A poll with a waker other than
    /// a running task's, or outside a poll cycle of that task's
    /// executor, raises `WrongWaker`.
    pub async fn async_wait_with(&'static self, release: impl FnOnce()) {
        let mut waiter = pin!(AsyncWaiter::<L>::new());
        let mut release = Some(release);
        poll_fn(|cx| {
            let poll = L::with(|key| {
                if !waiter.is_armed() {
                    waiter.as_mut().link(key, self.async_arm(), cx);
                    core::task::Poll::Pending
                } else if !waiter.is_linked() {
                    waiter.as_mut().unlink(key);
                    core::task::Poll::Ready(())
                } else {
                    core::task::Poll::Pending
                }
            });
            if let Some(release) = release.take() {
                release();
            }
            poll
        })
        .await
    }
}

/// Names the notify a `Protected::async_with_barrier` future parks on.
/// Only constructible through
/// [`Notify::async_arm`](crate::sync::Notify::async_arm); a marker not
/// returned as [`BarrierResult::Wait`](crate::sync::BarrierResult::Wait)
/// queues nothing.
#[cfg(feature = "async")]
#[must_use = "return the marker as BarrierResult::Wait"]
pub struct AsyncWaitMarker<L: NestingLock + 'static> {
    notify: &'static Notify<L>,
}

#[cfg(feature = "async")]
impl<L: NestingLock + 'static> AsyncWaitMarker<L> {
    #[inline]
    pub(crate) fn new(notify: &'static Notify<L>) -> Self {
        AsyncWaitMarker { notify }
    }
}

/// A task's entry on a [`Notify`] wait queue, owned by the future that
/// waits; see the module docs.
#[cfg(feature = "async")]
pub(crate) struct AsyncWaiter<L: NestingLock + 'static> {
    entry: WaitQueueEntry,
    /// The notify of the last `link`; `None` after `unlink`. With `Some`
    /// and the entry off the queue, a notifier popped it and no poll has
    /// observed the wake.
    notify: Option<&'static Notify<L>>,
    _pin: PhantomPinned,
}

// SAFETY: `entry` is touched by the owning task's polls, the drop and
// the notifier, all under `L`; `notify` is `Sync` for `L: Sync`.
#[cfg(feature = "async")]
unsafe impl<L: NestingLock + Sync + 'static> Send for AsyncWaiter<L> {}

#[cfg(feature = "async")]
impl<L: NestingLock + 'static> AsyncWaiter<L> {
    pub(crate) const fn new() -> Self {
        AsyncWaiter {
            entry: WaitQueueEntry::new(),
            notify: None,
            _pin: PhantomPinned,
        }
    }

    /// Whether the last of `link` and `unlink` was `link`.
    pub(crate) fn is_armed(&self) -> bool {
        self.notify.is_some()
    }

    /// Whether the entry is on a wait queue. Read under `L`.
    pub(crate) fn is_linked(&self) -> bool {
        self.entry.wait_queue_link.in_list()
    }

    /// Queue the unlinked entry on the notify `marker` names, for the
    /// task `cx` polls, at its executor's priority. `key` holds `L`.
    /// Raises `WrongWaker` unless `cx`'s waker is a running task's and
    /// the call is nested in a poll cycle of that task's executor.
    pub(crate) fn link(
        self: Pin<&mut Self>,
        key: L::Key<'_>,
        marker: AsyncWaitMarker<L>,
        cx: &core::task::Context<'_>,
    ) {
        let notify = marker.notify;
        let (task, executor) = task_and_executor(cx);
        let task = task.get_ref();
        // SAFETY: the fields are written in place; `entry` is not on a
        // list, so nothing points into it.
        let this = unsafe { self.get_unchecked_mut() };
        debug_assert!(!this.entry.wait_queue_link.in_list());
        // SAFETY: `task` is `'static`.
        unsafe { this.entry.init_for::<RawTask>(task) };
        this.notify = Some(notify);
        // SAFETY: the waiter is pinned; the entry stays in place until
        // `unlink` or the drop removes it from the queue.
        let entry = unsafe { Pin::new_unchecked(&this.entry) };
        notify.link_entry(key, entry, executor.priority());
    }

    /// Take the entry off the notify of the last `link`: remove a queued
    /// entry, or observe the wake that popped it. `key` holds `L`.
    pub(crate) fn unlink(self: Pin<&mut Self>, key: L::Key<'_>) {
        // SAFETY: nothing is moved.
        let this = unsafe { self.get_unchecked_mut() };
        if let Some(notify) = this.notify.take() {
            // SAFETY: as in `link`.
            let entry = unsafe { Pin::new_unchecked(&this.entry) };
            notify.unlink_entry(key, entry);
        }
    }
}

#[cfg(feature = "async")]
impl<L: NestingLock + 'static> Drop for AsyncWaiter<L> {
    fn drop(&mut self) {
        if let Some(notify) = self.notify {
            // SAFETY: the entry has not moved since `link`.
            let entry = unsafe { Pin::new_unchecked(&self.entry) };
            notify.release_entry(entry);
        }
    }
}

#[pinned_drop]
impl<L: NestingLock> PinnedDrop for Notify<L> {
    fn drop(self: Pin<&mut Self>) {
        // A queued thread's `wait_queue` handle points at this wait
        // queue, and its entry's back pointer points at the queue's head.
        // Releasing the storage leaves both dangling. A waiter holds a
        // `'static` reference to the notify, and its wake or timeout
        // unlinks its entry, so the queue is empty at drop.
        let this = self.project();
        // SAFETY: `Drop` has exclusive access to the wait queue, and the
        // notify is pinned, so the read needs no lock.
        let list = unsafe { Pin::new_unchecked(&*this.wait_queue.as_ptr()) };
        if !list.is_empty() {
            kernel_panic(&KernelPanic::WaitQueueDropped);
        }
    }
}

impl<L: NestingLock> Default for Notify<L> {
    fn default() -> Notify<L> {
        Notify::new()
    }
}

unsafe impl<L: NestingLock + Sync> Sync for Notify<L> {}
