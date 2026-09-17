//! Wait queue with notify-one / notify-all wake semantics.
//!
//! Waiters call [`Notify::arm`] from inside a
//! [`Protected::with_barrier`] / [`Protected::with_barrier_until`]
//! closure that shares the same `L`. Notifiers call
//! [`Notify::notify_one`] or [`Notify::notify_all`]. The
//! highest-priority waiter is woken first.
//!
//! For wait paths with no paired user data, [`Notify::wait`],
//! [`Notify::wait_until`], and [`Notify::async_wait`] block directly
//! on the notify.
//!
//! ```ignore
//! use scars::prelude::*;
//! use scars::sync::{CoreCeilingLock, Notify, Protected, BarrierResult};
//!
//! const CEILING: Priority = Priority::thread(5);
//!
//! static DATA: Protected<u32, CoreCeilingLock<CEILING>> = Protected::new(0);
//! static READY: Notify<CoreCeilingLock<CEILING>> = Notify::new();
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
//! DATA.with(|_, d| {
//!     *d += 1;
//!     READY.notify_one();
//! });
//! ```

use crate::Priority;
use crate::kernel::scheduler::{ExecutionContext, RESCHEDULE_KIND_BLOCK_CURRENT, Scheduler};
use crate::kernel::waiter::{WaitList, WaitQueueEntry, WaitQueueHandle, WaitQueueVTable};
use crate::runtime_error;
use crate::sync::lock::preempt_lock::PreemptLockKey;
#[cfg(feature = "async")]
use crate::sync::protected::AsyncWaitMarker;
use crate::sync::protected::WaitMarker;
use crate::sync::{NestingLock, PreemptLock, Protected, TimedOut};
use crate::task::raw_task::RawTask;
use crate::time::Instant;
use core::future::poll_fn;
use core::marker::PhantomPinned;
use core::pin::Pin;
use pin_project::{pin_project, pinned_drop};

/// Wait queue with notify-one / notify-all wake semantics. See the
/// [module docs](self) for the integration patterns.
#[pin_project(PinnedDrop)]
pub struct Notify<L: NestingLock> {
    #[pin]
    wait_list: Protected<WaitList, L>,

    /// Queued entries are intrusive: the waiter's `wait_queue` handle
    /// points at `wait_list`, and the entry's own back pointer points
    /// into it. The arming call returns while the waiter is still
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
            wait_list: Protected::new(WaitList::new()),
            _pin: PhantomPinned,
        }
    }

    /// Push the thread's wait entry into the wait list and write its
    /// `wait_queue` handle. Caller commits the suspend.
    fn arm_current_thread(
        self: Pin<&Self>,
        key: L::Key<'_>,
        thread: Pin<&'static crate::thread::RawThread>,
    ) {
        let wait_list = self.project_ref().wait_list;
        wait_list.with_pin_key(key, |_, list: Pin<&mut WaitList>| {
            PreemptLock::with(|pkey| {
                let entry = thread.get_wait_entry();
                list.push_priority(thread.waiting_priority(pkey), entry);
                let handle = unsafe {
                    WaitQueueHandle::from_raw(
                        &self.get_ref().wait_list as *const Protected<WaitList, L> as *const (),
                        Self::VTABLE as *const _,
                    )
                };
                thread.arm_wait(pkey, handle);
            });
        });
    }

    /// Enqueue the current thread on this notify. The returned
    /// [`WaitMarker`] must be bubbled out of the enclosing
    /// [`Protected::with_barrier`] / [`Protected::with_barrier_until`]
    /// closure as `BarrierResult::Wait(marker)`; the barrier loop
    /// suspends the thread on commit. The thread wakes on
    /// [`notify_one`](Self::notify_one) or
    /// [`notify_all`](Self::notify_all).
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::InterruptHandlerViolation`] in an interrupt
    /// handler.
    pub fn arm(&'static self, key: L::Key<'_>) -> WaitMarker {
        let thread = match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => t,
            ExecutionContext::Interrupt(_) => {
                runtime_error!(RuntimeError::InterruptHandlerViolation);
            }
        };
        Pin::static_ref(self).arm_current_thread(key, thread);
        WaitMarker::new()
    }

    /// Arm the current thread on this notify without committing the
    /// block. Used by `wait`/`wait_until` and by composite primitives
    /// (the inheritance lock) that must arm inside another lock's
    /// closure and commit the block separately.
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::InterruptHandlerViolation`] in an interrupt
    /// handler.
    pub(crate) fn arm_current(self: Pin<&Self>) {
        let thread = match Scheduler::current_execution_context() {
            ExecutionContext::Thread(t) => t,
            ExecutionContext::Interrupt(_) => {
                runtime_error!(RuntimeError::InterruptHandlerViolation);
            }
        };
        L::with(|key| self.arm_current_thread(key, thread));
    }

    /// Arm the current thread, run `between`, then suspend until
    /// [`notify_one`](Self::notify_one) / [`notify_all`](Self::notify_all)
    /// wakes it.
    ///
    /// `between` runs *after* the waiter is queued and *before* the
    /// block is committed. A condvar passes `|| guard.unlock()` here:
    /// releasing the mutex only after arming closes the lost-wakeup
    /// window, and a notify delivered in the gap between `between` and
    /// the commit is absorbed by the drain gate (`block_current`).
    /// Committing the block outside the wait-list `L::with` also lets
    /// the lock's ceiling threshold drop before the drain runs.
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::InterruptHandlerViolation`] in an interrupt
    /// handler.
    pub fn wait_with(&'static self, between: impl FnOnce()) {
        Pin::static_ref(self).arm_current();
        between();
        Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
    }

    /// Like [`wait_with`](Self::wait_with), but bounded by `deadline`.
    /// Returns `Ok(())` on notifier wake or `Err(TimedOut)` if the
    /// deadline elapses first.
    pub fn wait_until_with(
        &'static self,
        deadline: Instant,
        between: impl FnOnce(),
    ) -> Result<(), TimedOut> {
        Pin::static_ref(self).arm_current();
        between();
        Scheduler::set_current_pending_block_deadline(Some(deadline));
        Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
        Scheduler::take_last_wait_timed_out()
    }

    /// Block the current thread until [`notify_one`](Self::notify_one)
    /// or [`notify_all`](Self::notify_all) wakes it. For callers that
    /// pair this notify with user data, use [`arm`](Self::arm) inside
    /// [`Protected::with_barrier`] instead.
    ///
    /// Must be called from a thread context. Raises
    /// [`RuntimeError::InterruptHandlerViolation`] in an interrupt
    /// handler.
    pub fn wait(&'static self) {
        self.wait_with(|| {});
    }

    /// Like [`wait`](Self::wait), but bounded by `deadline`. Returns
    /// `Ok(())` on notifier wake or `Err(TimedOut)` if the deadline
    /// elapses first.
    pub fn wait_until(&'static self, deadline: Instant) -> Result<(), TimedOut> {
        self.wait_until_with(deadline, || {})
    }

    /// Task counterpart of [`arm`](Self::arm): queues the polling task
    /// on this notify from inside a
    /// [`Protected::async_with_barrier`] closure that shares the same
    /// `L`, and returns the marker the closure bubbles out as
    /// `BarrierResult::Wait`. A task already queued here from an
    /// earlier poll stays where it is. Polled only by a SCARS executor:
    /// the waker's data is the task. A task waits on one queue at a
    /// time; its single wait entry is what gets queued.
    #[cfg(feature = "async")]
    pub fn async_arm(
        &'static self,
        key: L::Key<'_>,
        cx: &core::task::Context<'_>,
    ) -> AsyncWaitMarker {
        // SAFETY: SCARS executors build wakers whose data pointer is
        // the polled `RawTask`, statically allocated for the task's
        // lifetime.
        let task = unsafe { &*(cx.waker().data() as *const RawTask) };
        // SAFETY: `task.waiter` is pinned in the task, which itself is
        // pinned for its lifetime.
        let entry = unsafe { Pin::new_unchecked(&task.waiter) };
        Pin::static_ref(&self.wait_list).with_pin_key(key, |_, mut list: Pin<&mut WaitList>| {
            if !entry.wait_queue_link.in_list() {
                list.as_mut().push_priority(task.wait_priority(), entry);
            }
        });
        // SAFETY: the entry was queued on `wait_list` under `L`; both
        // are `'static`, and `dequeue_task` removes the entry under `L`
        // only while it is linked.
        unsafe {
            AsyncWaitMarker::new(
                Self::dequeue_task,
                &self.wait_list as *const Protected<WaitList, L> as *const (),
                &task.waiter,
            )
        }
    }

    /// Removes a task's entry from the wait list at `queue` when a
    /// barrier future is dropped while queued.
    ///
    /// # Safety
    /// `queue` is the `wait_list` of a live `Notify<L>` and `entry` a
    /// task's wait entry that outlives the call.
    #[cfg(feature = "async")]
    unsafe fn dequeue_task(queue: *const (), entry: *const WaitQueueEntry) {
        let entry = unsafe { Pin::new_unchecked(&*entry) };
        // Fast path: a notifier already unlinked the entry.
        if !entry.wait_queue_link.in_list() {
            return;
        }
        // SAFETY: the caller's contract; the pin lift is sound because
        // arming requires a pinned `Notify`.
        let wait_list = unsafe { Pin::new_unchecked(&*(queue as *const Protected<WaitList, L>)) };
        wait_list.with_pin(|_, mut list: Pin<&mut WaitList>| {
            // Re-check under `L`: a notifier may have popped the entry
            // since the fast-path read.
            if entry.wait_queue_link.in_list() {
                list.as_mut().remove(entry);
            }
        });
    }

    /// Park the current async task until
    /// [`notify_one`](Self::notify_one) or
    /// [`notify_all`](Self::notify_all) wakes it. The async
    /// counterpart of [`wait`](Self::wait).
    pub async fn async_wait(&'static self) {
        self.async_wait_with(|| {}).await
    }

    /// Enqueue the current async task on this notify, run `between`,
    /// then park until [`notify_one`](Self::notify_one) /
    /// [`notify_all`](Self::notify_all) wakes it. The async
    /// counterpart of [`wait_with`](Self::wait_with).
    ///
    /// `between` runs *after* the task is queued and *before* the poll
    /// reports `Pending`, with the wait list's `L` released. An async
    /// condvar passes `|| guard.unlock()` here: releasing the mutex
    /// only after arming closes the lost-wakeup window. A task has no
    /// drain gate to absorb a notify delivered before it is queued, so
    /// the arm must precede `between`.
    pub async fn async_wait_with(&'static self, between: impl FnOnce()) {
        let mut dequeue = DequeueOnDrop {
            notify: self,
            entry: None,
        };
        let mut between = Some(between);
        poll_fn(|cx| {
            let wait_list = Pin::static_ref(&self.wait_list);
            let poll = wait_list.with_pin(|_, mut list: Pin<&mut WaitList>| {
                let task = unsafe { &*(cx.waker().data() as *const RawTask) };
                if dequeue.entry.is_none() {
                    // SAFETY: `task.waiter` is pinned in the task,
                    // which itself is pinned for its lifetime.
                    let entry = unsafe { Pin::new_unchecked(&task.waiter) };
                    list.as_mut().push_priority(task.wait_priority(), entry);
                    dequeue.entry = Some(EntryPtr(&task.waiter));
                    core::task::Poll::Pending
                } else if !task.waiter.wait_queue_link.in_list() {
                    core::task::Poll::Ready(())
                } else {
                    core::task::Poll::Pending
                }
            });
            // The first poll queues the task, so `between` runs armed
            // and with `L` released.
            if let Some(between) = between.take() {
                between();
            }
            poll
        })
        .await
    }

    /// Wake the highest-priority waiter, if any. No-op if no waiter
    /// is enqueued.
    pub fn notify_one(&'static self) {
        Pin::static_ref(self).notify_one_pinned()
    }

    /// [`notify_one`](Self::notify_one) for a pinned, non-`'static`
    /// notify: the composite primitives reach their wait list by pin
    /// projection rather than through a `'static` reference.
    pub(crate) fn notify_one_pinned(self: Pin<&Self>) {
        let wait_list = self.project_ref().wait_list;
        wait_list.with_pin(|_, mut list| {
            if let Some(entry) = list.as_mut().pop_front() {
                entry.notify();
            }
        });
    }

    /// Wake every waiter currently enqueued.
    pub fn notify_all(&'static self) {
        Pin::static_ref(self).notify_all_pinned()
    }

    /// [`notify_all`](Self::notify_all) for a pinned, non-`'static`
    /// notify; see [`notify_one_pinned`](Self::notify_one_pinned).
    pub(crate) fn notify_all_pinned(self: Pin<&Self>) {
        let wait_list = self.project_ref().wait_list;
        wait_list.with_pin(|_, mut list| {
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
        _pkey: PreemptLockKey<'_>,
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
        let wait_list = unsafe { Pin::new_unchecked(&*(queue as *const Protected<WaitList, L>)) };
        wait_list
            .kernel_try_with_pin(|_, mut list: Pin<&mut WaitList>| {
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
        let wait_list = unsafe { Pin::new_unchecked(&*(queue as *const Protected<WaitList, L>)) };
        wait_list
            .kernel_try_with_pin(|_, list: Pin<&mut WaitList>| {
                // Re-check under `L`: a concurrent pop may have
                // unlinked the entry; reinserting it would corrupt
                // the list.
                if entry.wait_queue_link.in_list() {
                    list.reinsert(priority, entry);
                }
            })
            .map_err(|_| ())
    }
}

#[pinned_drop]
impl<L: NestingLock> PinnedDrop for Notify<L> {
    fn drop(self: Pin<&mut Self>) {
        // A queued waiter's `wait_queue` handle points into this wait
        // list, and its entry's back pointer points at the list head.
        // Releasing the storage here would leave both dangling, so a
        // non-empty list at drop is a use error rather than a state the
        // kernel can recover from.
        let this = self.project();
        // SAFETY: `Drop` has exclusive access to the wait list, and the
        // notify is pinned, so the read needs no lock.
        let list = unsafe { Pin::new_unchecked(&*this.wait_list.as_ptr()) };
        if !list.is_empty() {
            panic!("Notify dropped while a waiter is still queued on it");
        }
    }
}

/// Unlinks a task's wait entry when an [`Notify::async_wait`] future
/// is dropped before completing. A completed wait was already unlinked
/// by the notifier, so the fast path takes no lock.
struct DequeueOnDrop<L: NestingLock + 'static> {
    notify: &'static Notify<L>,
    entry: Option<EntryPtr>,
}

/// The waiting task's entry, by pointer. It lives in the task's `RawTask`,
/// in a static pool, for as long as the future, and is only dereferenced
/// under the notify's `L`.
#[derive(Clone, Copy)]
struct EntryPtr(*const WaitQueueEntry);

// SAFETY: see the type docs. `Send` keeps a future that holds the wait
// across an `.await` spawnable across contexts.
unsafe impl Send for EntryPtr {}

impl<L: NestingLock> Drop for DequeueOnDrop<L> {
    fn drop(&mut self) {
        let Some(EntryPtr(entry)) = self.entry else {
            return;
        };
        // SAFETY: the entry lives in the `RawTask`, which outlives the
        // future being dropped here.
        let entry = unsafe { Pin::new_unchecked(&*entry) };
        if !entry.wait_queue_link.in_list() {
            return;
        }
        let wait_list = Pin::static_ref(&self.notify.wait_list);
        wait_list.with_pin(|_, mut list: Pin<&mut WaitList>| {
            // Re-check under `L`: a notifier may have popped the
            // entry since the fast-path read.
            if entry.wait_queue_link.in_list() {
                list.as_mut().remove(entry);
            }
        });
    }
}

impl<L: NestingLock> Default for Notify<L> {
    fn default() -> Notify<L> {
        Notify::new()
    }
}

unsafe impl<L: NestingLock + Sync> Sync for Notify<L> {}
