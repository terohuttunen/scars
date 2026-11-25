//! Spinlock for state shared between cores.
//!
//! The other locks in this module exclude contexts on the calling core
//! only: they raise that core's interrupt threshold or suppress its
//! thread switches, neither of which another core observes. `SpinLock`
//! is for state a second core can reach.
//!
//! Acquisition masks interrupts on the calling core, then takes the
//! platform's global lock, which excludes the other cores
//! (`CoreController::acquire_global_lock`). Masking excludes the
//! interrupts and threads of this core and keeps the holder from being
//! preempted mid-section. The masking is the khal's local lock, counted
//! per core with the interrupt locks and every other holder on the
//! core: the last release restores the interrupt state from before the
//! first acquisition, in whatever order the guards drop.
//!
//! The global lock is one per platform, re-entrant on the holding core.
//! Every spin lock takes it, and so does the platform's
//! `critical-section` implementation where the khal provides one: they
//! exclude each other across cores, and a core holding one takes
//! another without waiting. A waiter spins for the whole of the
//! holder's section, with no ceiling or inheritance protocol bounding
//! it. Keep sections short and do not block while holding one. A guard
//! that an interrupt or event handler holds at its return raises
//! `LockHeldAtHandlerReturn`.
//!
//! The instance's flag marks it held. Only the core holding the global
//! lock reaches it, so a set flag means the calling core holds this
//! lock already: `lock` raises `LockAlreadyHeld` and `try_lock` returns
//! `WouldBlock`. `try_lock` also returns `WouldBlock` while another
//! core holds the global lock.
//!
//! `SpinLock` implements [`LockOps`] and [`ScopedLock`] but not
//! [`NestingLock`](super::NestingLock), so it backs
//! [`Guarded`](crate::sync::Guarded) but none of the key-token types
//! such as [`Protected`](crate::sync::Protected).

use super::interrupt_lock::{acquire_interrupt_lock_inner, release_interrupt_lock_inner};
use super::{LockOps, ScopedLock, TryLockError, TryLockResult, Unlock};
use crate::kernel::hal::{acquire_global_lock, release_global_lock, try_acquire_global_lock};
#[cfg(feature = "track-locks")]
use crate::kernel::lock_tracking::{self, LockKind, TrackingSlot};
use crate::sync::atomic::{AtomicBool, Ordering};
use core::marker::PhantomData;

pub struct SpinLock {
    /// Set while a guard holds the lock. Read and written under the
    /// global lock alone, which orders the accesses across cores, so
    /// `Relaxed` suffices.
    locked: AtomicBool,
}

pub struct SpinLockGuard<'a> {
    lock: &'a SpinLock,
    /// Whether this guard still owns the lock. `Unlock::unlock` clears
    /// it so a later `Drop` releases nothing a second time.
    held: bool,
    /// The guard's slot in its context's lock tracker, while `held`.
    #[cfg(feature = "track-locks")]
    tracking: TrackingSlot,
    /// The call that took the lock, which `relock` records again.
    #[cfg(feature = "track-locks")]
    location: &'static core::panic::Location<'static>,
    _phantom: PhantomData<*const ()>,
}

impl SpinLock {
    pub const fn new() -> Self {
        SpinLock {
            locked: AtomicBool::new(false),
        }
    }

    /// Mask interrupts, take the global lock, and mark this lock held.
    /// Raises `LockAlreadyHeld` when the calling core holds it already.
    fn acquire(&self) {
        // SAFETY: paired with `SpinLockGuard::release`, on this core: the
        // guard is `!Send`.
        unsafe { acquire_interrupt_lock_inner() };
        // SAFETY: the local lock taken above is held until
        // `SpinLockGuard::release` releases it, after the global release
        // this acquisition pairs with.
        unsafe { acquire_global_lock() };
        if self.locked.swap(true, Ordering::Relaxed) {
            crate::runtime_error!(RuntimeError::LockAlreadyHeld);
        }
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn lock(&self) -> SpinLockGuard<'_> {
        self.acquire();
        self.guard()
    }

    /// The guard of an acquisition the calling context made, tracked in
    /// its lock tracker with the location of the caller's caller.
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn guard(&self) -> SpinLockGuard<'_> {
        #[cfg(feature = "track-locks")]
        let location = core::panic::Location::caller();
        SpinLockGuard {
            lock: self,
            held: true,
            #[cfg(feature = "track-locks")]
            tracking: lock_tracking::track_guard(
                LockKind::Spin,
                self as *const _ as usize,
                location,
            ),
            #[cfg(feature = "track-locks")]
            location,
            _phantom: PhantomData,
        }
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_lock(&self) -> TryLockResult<SpinLockGuard<'_>> {
        // SAFETY: paired with a release below on failure, or with the
        // guard's release on success, as in `acquire`.
        unsafe { acquire_interrupt_lock_inner() };
        // SAFETY: as in `acquire`; a `false` return takes nothing.
        if !unsafe { try_acquire_global_lock() } {
            // SAFETY: pairs with the acquisition above.
            unsafe { release_interrupt_lock_inner() };
            return Err(TryLockError::WouldBlock);
        }
        if self.locked.swap(true, Ordering::Relaxed) {
            // SAFETY: pairs with the global acquisition above, under the
            // local lock.
            unsafe { release_global_lock() };
            // SAFETY: pairs with the acquisition above.
            unsafe { release_interrupt_lock_inner() };
            return Err(TryLockError::WouldBlock);
        }
        Ok(self.guard())
    }
}

impl SpinLockGuard<'_> {
    fn release(&mut self) {
        self.held = false;
        #[cfg(feature = "track-locks")]
        lock_tracking::untrack(self.tracking);
        self.lock.locked.store(false, Ordering::Relaxed);
        // SAFETY: pairs with the global acquisition in `lock`, `try_lock`
        // or `relock` that set `held`, under the local lock released
        // next.
        unsafe { release_global_lock() };
        // SAFETY: pairs with the acquisition in `lock`, `try_lock` or
        // `relock` that set `held`, on this core.
        unsafe { release_interrupt_lock_inner() };
    }
}

// `SpinLock` is `{ AtomicBool }`, so it derives `Send + Sync` on its own.

impl super::sealed::Sealed for SpinLock {}

impl LockOps for SpinLock {
    type Guard = SpinLockGuard<'static>;

    fn lock(&'static self) -> Self::Guard {
        self.lock()
    }

    fn try_lock(&'static self) -> TryLockResult<Self::Guard> {
        self.try_lock()
    }
}

impl ScopedLock for SpinLock {
    const DEFAULT: Self = Self::new();
}

impl Drop for SpinLockGuard<'_> {
    fn drop(&mut self) {
        if self.held {
            self.release();
        }
    }
}

impl Unlock for SpinLockGuard<'_> {
    unsafe fn unlock(&mut self) {
        if self.held {
            self.release();
        }
    }

    fn relock(&mut self) {
        if self.held {
            crate::runtime_error!(RuntimeError::LockAlreadyHeld);
        }
        self.lock.acquire();
        #[cfg(feature = "track-locks")]
        {
            self.tracking = lock_tracking::track_guard(
                LockKind::Spin,
                self.lock as *const _ as usize,
                self.location,
            );
        }
        self.held = true;
    }
}
