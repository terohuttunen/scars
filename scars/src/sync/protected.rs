//! Closure-scoped exclusive access to a wrapped value.
//!
//! [`Protected<T, L>`] owns a `T` and exposes it only inside a closure
//! passed to [`Protected::with`] or [`Protected::with_key`]. Mutual
//! exclusion is provided by acquiring `L` for the duration of the
//! closure. Same-task re-entry raises
//! [`RuntimeError::LockAlreadyHeld`].
//!
//! [`PinProtected<T, L>`] is the pinned form: its closures receive the
//! value as `Pin<&mut T>`, and no accessor hands it out unpinned, so a
//! value that is not `Unpin` stays in place once reached.
//!
//! ```ignore
//! use scars::prelude::*;
//! use scars::sync::{CeilingLock, Protected};
//!
//! const CEILING: Priority = Priority::thread(5);
//!
//! static COUNTER: Protected<u32, CeilingLock<CEILING>> = Protected::new(0);
//!
//! COUNTER.with(|_, c| *c += 1);
//! let v = COUNTER.with(|_, c| *c);
//! ```
//!
//! The barriers wait for a condition on the value. A thread's
//! [`Protected::with_barrier`] closure arms a
//! [`Notify`](crate::sync::Notify) with
//! [`Notify::arm`](crate::sync::Notify::arm) and returns
//! [`BarrierResult::Wait`]; the barrier suspends the thread and re-runs
//! the closure on wake. A task's [`Protected::async_with_barrier`]
//! closure names the notify with
//! [`Notify::async_arm`](crate::sync::Notify::async_arm); the barrier
//! future owns the wait entry
//! (`AsyncWaiter`) and links it on the named notify under the same
//! `L` acquisition as the closure, so the check and the arm are one
//! critical section. On every poll the future unlinks the entry a wake
//! from another source left queued before the closure runs again;
//! dropping the future unlinks it, or passes on a wake no poll
//! observed. The entry is linked only while the future is pinned, so
//! the notify's list never points into released storage; the future is
//! `Send` for `L: Sync`.

use crate::cell::LockedCell;
#[cfg(feature = "multithreading")]
use crate::kernel::scheduler::{RESCHEDULE_KIND_BLOCK_CURRENT, Scheduler};
use crate::runtime_error;
#[cfg(all(feature = "multithreading", feature = "async"))]
use crate::sync::notify::{AsyncWaitMarker, AsyncWaiter};
use crate::sync::{NestingLock, TryLockError};
use core::cell::UnsafeCell;
#[cfg(feature = "multithreading")]
use core::marker::PhantomData;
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

    /// The wrapped value, through exclusive access to the `Protected`:
    /// no section is open while the caller holds it, and no lock is
    /// taken.
    pub fn get_mut(&mut self) -> &mut T {
        self.inner.get_mut()
    }

    /// Run `f` with exclusive access to the wrapped value, using a key
    /// the caller already holds.
    pub fn with_key<R>(&self, key: L::Key<'_>, f: impl FnOnce(L::Key<'_>, &mut T) -> R) -> R {
        if self.in_use.replace(key, true) {
            runtime_error!(RuntimeError::LockAlreadyHeld);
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
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with<R>(&self, f: impl FnOnce(L::Key<'_>, &mut T) -> R) -> R {
        L::with(|key| self.with_key(key, f))
    }

    /// Try to acquire `L` without blocking and run `f`. Returns
    /// `Err(TryLockError::WouldBlock)` if `L` is unavailable or the
    /// calling task is already inside this `Protected`.
    #[cfg_attr(feature = "track-locks", track_caller)]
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
}

// Block-and-retry barrier helpers.
#[cfg(feature = "multithreading")]
impl<T, L: NestingLock> Protected<T, L> {
    /// Run `f` repeatedly under `with` until it returns
    /// [`BarrierResult::Done`]. On [`BarrierResult::Wait`] the calling
    /// thread suspends until notified, then the loop retries. The key,
    /// the value borrow and the marker of one run share the section's
    /// lifetime `'k`, so the marker `f` returns ends at the barrier.
    ///
    /// Thread only, with no preempt or ceiling lock held and interrupts
    /// enabled, whether or not `f` returns `Wait`; raises `NotInThread`
    /// from an interrupt handler, `IdleThreadBlocked` from the idle
    /// thread and `BlockedUnderLock` otherwise.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with_barrier<R, F>(&self, mut f: F) -> R
    where
        F: for<'k> FnMut(L::Key<'k>, &'k mut T) -> BarrierResult<R, WaitMarker<'k>>,
    {
        Scheduler::check_may_block();
        loop {
            if let Some(r) = self.with(|key, t| Self::commit_barrier(f(L::upcast_key(key), t))) {
                return r;
            }
            // L is released: the lock's ceiling threshold, if any, drops
            // before `block_current` runs.
            Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
            // Wake; loop and re-run the closure.
        }
    }

    /// Like [`with_barrier`](Self::with_barrier) but bounded by
    /// `deadline`. Returns `Err(TimedOut)` if `deadline` elapses
    /// before the closure returns [`BarrierResult::Done`]. Checks its
    /// caller as `with_barrier` does.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with_barrier_until<R, F>(
        &self,
        deadline: crate::time::Instant,
        mut f: F,
    ) -> Result<R, TimedOut>
    where
        F: for<'k> FnMut(L::Key<'k>, &'k mut T) -> BarrierResult<R, WaitMarker<'k>>,
    {
        Scheduler::check_may_block();
        loop {
            if let Some(r) = self.with(|key, t| Self::commit_barrier(f(L::upcast_key(key), t))) {
                return Ok(r);
            }
            // L is released, as in `with_barrier`.
            Scheduler::set_current_pending_block_deadline(Some(deadline));
            Scheduler::set_pending_reschedule(RESCHEDULE_KIND_BLOCK_CURRENT);
            Scheduler::take_last_wait_timed_out()?;
        }
    }

    /// The value of a `Done`, or `None` for a `Wait`, whose arm is
    /// committed here, inside the section that armed it: the marker
    /// does not outlive the key, and the arm stays in force past the
    /// section's release for the caller to pend the block.
    fn commit_barrier<'k, R>(result: BarrierResult<R, WaitMarker<'k>>) -> Option<R> {
        match result {
            BarrierResult::Done(r) => Some(r),
            BarrierResult::Wait(marker) => {
                marker.commit();
                None
            }
        }
    }
}

// Task barrier.
#[cfg(all(feature = "multithreading", feature = "async"))]
impl<T, L: NestingLock + 'static> Protected<T, L> {
    /// Async counterpart of [`with_barrier`](Self::with_barrier): runs
    /// `f` under `with` on every poll until it returns
    /// [`BarrierResult::Done`]; on [`BarrierResult::Wait`] the future
    /// parks on the notify `f` named with
    /// [`Notify::async_arm`](crate::sync::Notify::async_arm). `f` runs
    /// in the executor's context and must not block. A poll with a waker
    /// other than a running task's, or outside a poll cycle of that
    /// task's executor, raises `WrongWaker`.
    pub async fn async_with_barrier<R, F>(&self, mut f: F) -> R
    where
        F: FnMut(L::Key<'_>, &mut T) -> BarrierResult<R, AsyncWaitMarker<L>>,
    {
        let mut waiter = core::pin::pin!(AsyncWaiter::<L>::new());
        core::future::poll_fn(|cx| {
            self.with(|key, t| {
                waiter.as_mut().unlink(key);
                match f(key, t) {
                    BarrierResult::Done(r) => core::task::Poll::Ready(r),
                    BarrierResult::Wait(marker) => {
                        waiter.as_mut().link(key, marker, cx);
                        core::task::Poll::Pending
                    }
                }
            })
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
/// The marker owns the arm until the barrier takes it over with
/// `commit`. Dropping it any other way undoes the arm,
/// so an [`arm`](crate::sync::Notify::arm) whose marker never reaches a
/// barrier cannot leave the thread queued on a wait queue it will never
/// block on.
///
/// `'k` is the lifetime of the key the arm took, so the marker does
/// not outlive the section that armed it: the barrier commits it
/// inside that section and pends the block after the release; a
/// marker dropped instead undoes the arm inside the section. `!Send`
/// and `!Sync`: the drop undoes the arm of the thread that runs it.
#[cfg(feature = "multithreading")]
#[must_use = "dropping the marker undoes the arm; return it as BarrierResult::Wait"]
pub struct WaitMarker<'k> {
    _key: PhantomData<*const &'k ()>,
}

#[cfg(feature = "multithreading")]
impl<'k> WaitMarker<'k> {
    #[inline]
    pub(crate) fn new() -> Self {
        WaitMarker { _key: PhantomData }
    }

    /// Hand the arm to the barrier, which pends the block once the
    /// section is released. Skips the disarm that `Drop` would
    /// otherwise perform.
    #[inline]
    pub(crate) fn commit(self) {
        core::mem::forget(self);
    }
}

#[cfg(feature = "multithreading")]
impl Drop for WaitMarker<'_> {
    fn drop(&mut self) {
        // Not committed: the caller armed a wait and abandoned it.
        Scheduler::disarm_current_wait();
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
pub enum BarrierResult<R, M> {
    /// Return this value from the barrier.
    Done(R),
    /// Suspend the waiter; on wake, retry the closure.
    Wait(M),
}

#[cfg(feature = "multithreading")]
pub use crate::kernel::scheduler::TimedOut;

unsafe impl<T: Send, L: NestingLock> Send for Protected<T, L> {}
unsafe impl<T: Send, L: NestingLock + Sync> Sync for Protected<T, L> {}

/// A value under the nesting lock `L`, reached pinned: `T` is
/// structurally pinned, and the closures that hold `L` receive it as
/// `Pin<&mut T>`. Same-task re-entry raises `LockAlreadyHeld`.
pub struct PinProtected<T, L: NestingLock> {
    /// The value. Never moved: reached as `Pin<&mut T>` inside a section
    /// of `L` with `in_use` set, and through `as_ptr`.
    inner: UnsafeCell<T>,
    /// Set while a closure holds the value. Under `L`.
    in_use: LockedCell<bool, L>,
}

impl<T, L: NestingLock> PinProtected<T, L> {
    /// Create a `PinProtected` wrapping `value`.
    pub const fn new(value: T) -> Self {
        Self {
            inner: UnsafeCell::new(value),
            in_use: LockedCell::new(false),
        }
    }

    /// Run `f` with pinned exclusive access to the wrapped value,
    /// using a key the caller already holds.
    pub fn with_key<R>(
        self: Pin<&Self>,
        key: L::Key<'_>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> R {
        if self.in_use.replace(key, true) {
            runtime_error!(RuntimeError::LockAlreadyHeld);
        }
        // SAFETY: `T` is structurally pinned in `PinProtected` — the
        // wrapper never moves it, the `UnsafeCell` shares the wrapper's
        // storage, the wrapper itself is pinned via the receiver, and no
        // accessor hands the value out unpinned. `in_use` rejects
        // same-task re-entry; the `Pin<&mut T>`'s lifetime is bound to
        // the closure body.
        let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
        let r = f(key, t);
        self.in_use.set(key, false);
        r
    }

    /// Acquire `L`, run `f` with pinned exclusive access, release.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with<R>(self: Pin<&Self>, f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R) -> R {
        L::with(|key| self.with_key(key, f))
    }

    /// Try to acquire `L` and run `f` with pinned exclusive access.
    /// Returns `Err(TryLockError::WouldBlock)` if `L` is unavailable
    /// or the calling task is already inside this `PinProtected`.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_with<R>(
        self: Pin<&Self>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> Result<R, TryLockError> {
        L::try_with(|key| {
            if self.in_use.replace(key, true) {
                Err(TryLockError::WouldBlock)
            } else {
                // SAFETY: as in `PinProtected::with_key`.
                let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
                let r = f(key, t);
                self.in_use.set(key, false);
                Ok(r)
            }
        })?
    }

    /// Like [`with_key`](Self::with_key), but returns
    /// `Err(TryLockError::WouldBlock)` instead of raising
    /// `LockAlreadyHeld` when the value is already borrowed. For kernel
    /// paths that may legitimately be reached while the value is in
    /// use and can skip their work in that case.
    #[cfg(feature = "multithreading")]
    pub(crate) fn try_with_key<R>(
        self: Pin<&Self>,
        key: L::Key<'_>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> Result<R, TryLockError> {
        if self.in_use.replace(key, true) {
            return Err(TryLockError::WouldBlock);
        }
        // SAFETY: as in `PinProtected::with_key`.
        let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
        let r = f(key, t);
        self.in_use.set(key, false);
        Ok(r)
    }

    /// [`try_with`](Self::try_with) with the kernel-drain
    /// admission rule of [`NestingLock::kernel_try_with`]. The
    /// `in_use` check is what rejects a wait queue whose holder was
    /// preempted mid-closure.
    #[cfg(feature = "multithreading")]
    pub(crate) fn kernel_try_with<R>(
        self: Pin<&Self>,
        f: impl FnOnce(L::Key<'_>, Pin<&mut T>) -> R,
    ) -> Result<R, TryLockError> {
        L::kernel_try_with(|key| {
            if self.in_use.replace(key, true) {
                Err(TryLockError::WouldBlock)
            } else {
                // SAFETY: as in `PinProtected::with_key`.
                let t = unsafe { Pin::new_unchecked(&mut *self.inner.get()) };
                let r = f(key, t);
                self.in_use.set(key, false);
                Ok(r)
            }
        })?
    }

    /// Raw pointer to the wrapped value, bypassing the lock and the
    /// re-entry guard. The caller is responsible for synchronization,
    /// and does not move the value.
    pub(crate) fn as_ptr(&self) -> *mut T {
        self.inner.get()
    }
}

/// `PinProtected` hands its closures the value as `Pin<&mut T>` alone.
///
/// ```compile_fail,E0277
/// #![no_std]
/// #![no_main]
///
/// use core::marker::PhantomPinned;
/// use core::pin::Pin;
/// use scars::sync::{PinProtected, PreemptLock};
///
/// static VALUE: PinProtected<PhantomPinned, PreemptLock> = PinProtected::new(PhantomPinned);
///
/// #[unsafe(no_mangle)]
/// fn unpinned() {
///     Pin::static_ref(&VALUE).with(|_, _: &mut PhantomPinned| {});
/// }
/// ```
#[cfg(doctest)]
struct PinProtectedHandsOutPinned;

unsafe impl<T: Send, L: NestingLock> Send for PinProtected<T, L> {}
unsafe impl<T: Send, L: NestingLock + Sync> Sync for PinProtected<T, L> {}
