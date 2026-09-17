//! Closure-scoped exclusive access to a wrapped value.
//!
//! [`Protected<T, L>`] owns a `T` and exposes it only inside a closure
//! passed to [`Protected::with`] or [`Protected::with_key`]. Mutual
//! exclusion is provided by acquiring `L` for the duration of the
//! closure. Same-task re-entry raises
//! [`RuntimeError::RecursiveLock`].
//!
//! ```ignore
//! use scars::prelude::*;
//! use scars::sync::{CoreCeilingLock, Protected};
//!
//! const CEILING: Priority = Priority::thread(5);
//!
//! static COUNTER: Protected<u32, CoreCeilingLock<CEILING>> = Protected::new(0);
//!
//! COUNTER.with(|_, c| *c += 1);
//! let v = COUNTER.with(|_, c| *c);
//! ```

use crate::cell::LockedCell;
#[cfg(feature = "multithreading")]
use crate::kernel::scheduler::{RESCHEDULE_KIND_BLOCK_CURRENT, Scheduler};
#[cfg(all(feature = "multithreading", feature = "async"))]
use crate::kernel::waiter::WaitQueueEntry;
use crate::runtime_error;
use crate::sync::{NestingLock, TryLockError};
use core::cell::UnsafeCell;
use core::pin::Pin;

pub struct Protected<T, L: NestingLock> {
    inner: UnsafeCell<T>,
    in_use: LockedCell<bool, L>,
}

impl<T, L: NestingLock> Protected<T, L> {
    /// Create a `Protected` wrapping `value`.
    pub const fn new(value: T) -> Self {
        Self {
            inner: UnsafeCell::new(value),
            in_use: LockedCell::new(false),
        }
    }

    /// Run `f` with exclusive access to the wrapped value, using a key
    /// the caller already holds.
    pub fn with_key<R>(&self, key: L::Key<'_>, f: impl FnOnce(L::Key<'_>, &mut T) -> R) -> R {
        if self.in_use.replace(key, true) {
            runtime_error!(RuntimeError::RecursiveLock);
        }
        // SAFETY: `key` witnesses `L` is held on this core; `in_use`
        // rejects same-task re-entry; the `&mut T` lifetime is bound
        // to the closure body.
        let t = unsafe { &mut *self.inner.get() };
        let r = f(key, t);
        self.in_use.set(key, false);
        r
    }

    /// Acquire `L`, run `f` with exclusive access, release.
    pub fn with<R>(&self, f: impl FnOnce(L::Key<'_>, &mut T) -> R) -> R {
        L::with(|key| self.with_key(key, f))
    }

    /// Raw pointer to the wrapped value, bypassing the lock and the
    /// re-entry guard. The caller is responsible for synchronization.
    pub(crate) fn as_ptr(&self) -> *mut T {
        self.inner.get()
    }

    /// Try to acquire `L` without blocking and run `f`. Returns
    /// `Err(TryLockError::WouldBlock)` if `L` is unavailable or the
    /// calling task is already inside this `Protected`.
    pub fn try_with<R>(&self, f: impl FnOnce(L::Key<'_>, &mut T) -> R) -> Result<R, TryLockError> {
        L::try_with(|key| {
            if self.in_use.replace(key, true) {
                Err(TryLockError::WouldBlock)
            } else {
                // SAFETY: as in `with_key`.
                let t = unsafe { &mut *self.inner.get() };
                let r = f(key, t);
                self.in_use.set(key, false);
                Ok(r)
            }
        })?
    }

    /// Like [`with_pin_key`](Self::with_pin_key), but returns
    /// `Err(TryLockError::WouldBlock)` instead of raising
    /// `RecursiveLock` when the value is already borrowed. For kernel
    /// paths that may legitimately be reached while the value is in
    /// use and can skip their work in that case.
    pub(crate) fn try_with_pin_key<R>(
        self: Pin<&Self>,
        key: L::Key<'_>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> Result<R, TryLockError> {
        if self.in_use.replace(key, true) {
            return Err(TryLockError::WouldBlock);
        }
        // SAFETY: as in `with_pin_key`.
        let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
        let r = f(key, t);
        self.in_use.set(key, false);
        Ok(r)
    }

    /// Run `f` with pinned exclusive access to the wrapped value,
    /// using a key the caller already holds. The pin receiver
    /// witnesses that `Protected` is pinned in place; `T` is declared
    /// structurally pinned in `Protected`.
    pub fn with_pin_key<R>(
        self: Pin<&Self>,
        key: L::Key<'_>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> R {
        if self.in_use.replace(key, true) {
            runtime_error!(RuntimeError::RecursiveLock);
        }
        // SAFETY: `T` is structurally pinned in `Protected` — the
        // wrapper never moves it, the `UnsafeCell` shares the wrapper's
        // storage, and the wrapper itself is pinned via the receiver.
        // `in_use` rejects same-task re-entry; the `Pin<&mut T>`'s
        // lifetime is bound to the closure body.
        let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
        let r = f(key, t);
        self.in_use.set(key, false);
        r
    }

    /// Acquire `L`, run `f` with pinned exclusive access, release.
    pub fn with_pin<R>(self: Pin<&Self>, f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R) -> R {
        L::with(|key| self.with_pin_key(key, f))
    }

    /// Try to acquire `L` and run `f` with pinned exclusive access.
    /// Returns `Err(TryLockError::WouldBlock)` if `L` is unavailable
    /// or the calling task is already inside this `Protected`.
    pub fn try_with_pin<R>(
        self: Pin<&Self>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> Result<R, TryLockError> {
        L::try_with(|key| {
            if self.in_use.replace(key, true) {
                Err(TryLockError::WouldBlock)
            } else {
                // SAFETY: as in `with_pin_key`.
                let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
                let r = f(key, t);
                self.in_use.set(key, false);
                Ok(r)
            }
        })?
    }

    /// [`try_with_pin`](Self::try_with_pin) with the kernel-drain
    /// admission rule of [`NestingLock::kernel_try_with`]. The
    /// `in_use` check is what rejects a wait list whose holder was
    /// preempted mid-closure.
    pub(crate) fn kernel_try_with_pin<R>(
        self: Pin<&Self>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> Result<R, TryLockError> {
        L::kernel_try_with(|key| {
            if self.in_use.replace(key, true) {
                Err(TryLockError::WouldBlock)
            } else {
                // SAFETY: as in `with_pin_key`.
                let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
                let r = f(key, t);
                self.in_use.set(key, false);
                Ok(r)
            }
        })?
    }
}

// Block-and-retry barrier helpers.
#[cfg(feature = "multithreading")]
impl<T, L: NestingLock> Protected<T, L> {
    /// Run `f` repeatedly under `with` until it returns
    /// [`BarrierResult::Done`]. On [`BarrierResult::Wait`] the calling
    /// thread suspends until notified, then the loop retries.
    pub fn with_barrier<R, F>(&self, mut f: F) -> R
    where
        F: FnMut(L::Key<'_>, &mut T) -> BarrierResult<R>,
    {
        loop {
            match self.with(|key, t| f(key, t)) {
                BarrierResult::Done(r) => return r,
                BarrierResult::Wait(marker) => {
                    // L is released here. Pend the block *outside* the
                    // closure so the lock's ceiling threshold (if any)
                    // drops before `block_current` runs.
                    marker.commit();
                    Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
                }
            }
            // Wake; loop and re-run the closure.
        }
    }

    /// Like [`with_barrier`](Self::with_barrier) but bounded by
    /// `deadline`. Returns `Err(TimedOut)` if `deadline` elapses
    /// before the closure returns [`BarrierResult::Done`].
    pub fn with_barrier_until<R, F>(
        &self,
        deadline: crate::time::Instant,
        mut f: F,
    ) -> Result<R, TimedOut>
    where
        F: FnMut(L::Key<'_>, &mut T) -> BarrierResult<R>,
    {
        loop {
            match self.with(|key, t| f(key, t)) {
                BarrierResult::Done(r) => return Ok(r),
                BarrierResult::Wait(marker) => {
                    // L released; write the deadline + pend the kind
                    // outside the closure.
                    marker.commit();
                    Scheduler::set_current_pending_block_deadline(Some(deadline));
                    Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
                }
            }
            Scheduler::take_last_wait_timed_out()?;
        }
    }

    /// Async counterpart of [`with_barrier`](Self::with_barrier): runs
    /// `f` under `with` on every poll until it returns
    /// [`BarrierResult::Done`]. On [`BarrierResult::Wait`] the polling
    /// task stays queued on the notify `f` armed with
    /// [`Notify::async_arm`](crate::sync::Notify::async_arm) and the
    /// poll reports `Pending`; the notifier's wake re-polls the task,
    /// which re-runs `f`. Dropping the future while queued dequeues the
    /// task. `f` runs in the executor's context and must not block.
    /// Polled only by a SCARS executor.
    #[cfg(feature = "async")]
    pub async fn async_with_barrier<R, F>(&self, mut f: F) -> R
    where
        F: FnMut(L::Key<'_>, &mut T, &core::task::Context<'_>) -> BarrierResult<R, AsyncWaitMarker>,
    {
        let mut marker: Option<AsyncWaitMarker> = None;
        core::future::poll_fn(|cx| {
            // A marker from an earlier poll dequeues the task if it is
            // still queued (a poll from another wake source). It goes
            // before `f`, whose re-arm would otherwise be undone by it.
            drop(marker.take());
            match self.with(|key, t| f(key, t, cx)) {
                BarrierResult::Done(r) => core::task::Poll::Ready(r),
                BarrierResult::Wait(m) => {
                    marker = Some(m);
                    core::task::Poll::Pending
                }
            }
        })
        .await
    }
}

/// Witness that the current thread has armed a wait inside a
/// `Protected::with_barrier{,_until}` closure. Only constructible
/// inside this crate, so user code cannot fabricate
/// [`BarrierResult::Wait`] without going through a primitive like
/// [`Notify::arm`](crate::sync::Notify::arm) that pairs construction
/// with enqueueing the thread.
///
/// The marker owns the arm until the barrier loop takes it over with
/// `commit`. Dropping it any other way undoes the arm,
/// so an [`arm`](crate::sync::Notify::arm) whose marker never reaches a
/// barrier cannot leave the thread queued on a wait list it will never
/// block on.
#[cfg(feature = "multithreading")]
#[must_use = "dropping the marker undoes the arm; return it as BarrierResult::Wait"]
pub struct WaitMarker {
    _seal: (),
}

#[cfg(feature = "multithreading")]
impl WaitMarker {
    #[inline]
    pub(crate) fn new() -> Self {
        WaitMarker { _seal: () }
    }

    /// Hand the arm to the barrier loop, which commits the block. Skips
    /// the disarm that `Drop` would otherwise perform.
    #[inline]
    pub(crate) fn commit(self) {
        core::mem::forget(self);
    }
}

#[cfg(feature = "multithreading")]
impl Drop for WaitMarker {
    fn drop(&mut self) {
        // Not committed: the caller armed a wait and abandoned it.
        Scheduler::disarm_current_wait();
    }
}

/// Witness that the polling task has been queued on a wait list inside
/// a `Protected::async_with_barrier` closure. Only constructible inside
/// this crate, through
/// [`Notify::async_arm`](crate::sync::Notify::async_arm), which pairs
/// construction with enqueueing the task's wait entry.
///
/// The barrier future holds the marker for as long as the task is
/// queued; dropping it dequeues the entry, if a notifier has not
/// already. A closure that arms and drops the marker without returning
/// it as [`BarrierResult::Wait`] leaves nothing queued.
#[cfg(all(feature = "multithreading", feature = "async"))]
#[must_use = "dropping the marker dequeues the task; return it as BarrierResult::Wait"]
pub struct AsyncWaitMarker {
    /// The wait list's monomorphized remove, which acquires the list's
    /// lock and unlinks `entry` while it is still linked.
    dequeue: unsafe fn(*const (), *const WaitQueueEntry),
    queue: *const (),
    entry: *const WaitQueueEntry,
}

// SAFETY: the pointers name a `'static` wait list and an entry
// embedded in a statically allocated task, both dereferenced only
// under the list's lock; a barrier future holding the marker across
// an `.await` stays spawnable across contexts.
#[cfg(all(feature = "multithreading", feature = "async"))]
unsafe impl Send for AsyncWaitMarker {}

#[cfg(all(feature = "multithreading", feature = "async"))]
impl AsyncWaitMarker {
    /// # Safety
    /// `entry` is queued on the wait list at `queue`, both outlive the
    /// marker, and `dequeue` removes `entry` from that list under its
    /// lock when the entry is still linked.
    #[inline]
    pub(crate) unsafe fn new(
        dequeue: unsafe fn(*const (), *const WaitQueueEntry),
        queue: *const (),
        entry: *const WaitQueueEntry,
    ) -> Self {
        AsyncWaitMarker {
            dequeue,
            queue,
            entry,
        }
    }
}

#[cfg(all(feature = "multithreading", feature = "async"))]
impl Drop for AsyncWaitMarker {
    fn drop(&mut self) {
        // SAFETY: the `new` constructor's contract.
        unsafe { (self.dequeue)(self.queue, self.entry) }
    }
}

/// Outcome of a [`Protected::with_barrier`] or
/// [`Protected::async_with_barrier`] closure iteration. `M` is the
/// marker the arming primitive returned: [`WaitMarker`] from
/// [`Notify::arm`](crate::sync::Notify::arm) for the thread barriers,
/// [`AsyncWaitMarker`] from
/// [`Notify::async_arm`](crate::sync::Notify::async_arm) for the async
/// one, so a closure cannot arm the wrong kind of waiter.
#[cfg(feature = "multithreading")]
pub enum BarrierResult<R, M = WaitMarker> {
    /// Return this value from the barrier.
    Done(R),
    /// Suspend the waiter; on wake, retry the closure.
    Wait(M),
}

#[cfg(feature = "multithreading")]
pub use crate::kernel::scheduler::TimedOut;

unsafe impl<T: Send, L: NestingLock> Send for Protected<T, L> {}
unsafe impl<T: Send, L: NestingLock + Sync> Sync for Protected<T, L> {}
