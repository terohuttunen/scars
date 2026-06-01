//! Spinlock for state shared between cores.
//!
//! The other locks in this module exclude contexts on the calling core
//! only: they raise that core's interrupt threshold or suppress its
//! thread switches, neither of which another core observes. `SpinLock`
//! is for state a second core can reach.
//!
//! Acquisition masks interrupts on the calling core, then busy-waits on
//! an atomic flag. Masking excludes the interrupts and threads of this
//! core and keeps the holder from being preempted mid-section; the flag
//! excludes the other cores. Release clears the flag and restores the
//! interrupt state saved at acquisition.
//!
//! The lock is not recursive: a second acquire on a core that already
//! holds it spins forever, because interrupts are masked and nothing on
//! that core can reach the release. There is no ceiling or inheritance
//! protocol bounding how long a waiter spins — it spins for the whole
//! of the holder's critical section. Keep sections short and do not
//! block while holding one.
//!
//! `SpinLock` implements [`LockOps`] and [`ScopedLock`] but not
//! [`NestingLock`](super::NestingLock), so it backs
//! [`Guarded`](crate::sync::Guarded) but none of the key-token types
//! such as [`Protected`](crate::sync::Protected).

use super::{LockOps, ScopedLock, TryLockError, TryLockResult, Unlock};
use crate::kernel::hal;
use crate::sync::atomic::{AtomicBool, Ordering};
use core::marker::PhantomData;

pub struct SpinLock {
    locked: AtomicBool,
}

pub struct SpinLockGuard<'a> {
    lock: &'a SpinLock,
    /// Interrupt-enable state from before this guard masked interrupts,
    /// restored on release.
    saved: bool,
    /// Whether this guard still owns the lock. `Unlock::unlock` clears
    /// it so a later `Drop` releases nothing a second time.
    held: bool,
    _phantom: PhantomData<*const ()>,
}

impl SpinLock {
    pub const fn new() -> Self {
        SpinLock {
            locked: AtomicBool::new(false),
        }
    }

    /// Busy-wait for the flag. Interrupts must already be masked on the
    /// calling core.
    #[inline]
    fn spin_acquire(&self) {
        while self.locked.swap(true, Ordering::Acquire) {
            while self.locked.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    pub fn lock(&self) -> SpinLockGuard<'_> {
        let saved = hal::acquire();
        self.spin_acquire();
        SpinLockGuard {
            lock: self,
            saved,
            held: true,
            _phantom: PhantomData,
        }
    }

    pub fn try_lock(&self) -> TryLockResult<SpinLockGuard<'_>> {
        let saved = hal::acquire();
        if self.locked.swap(true, Ordering::Acquire) {
            hal::restore(saved);
            Err(TryLockError::WouldBlock)
        } else {
            Ok(SpinLockGuard {
                lock: self,
                saved,
                held: true,
                _phantom: PhantomData,
            })
        }
    }
}

impl SpinLockGuard<'_> {
    fn release(&mut self) {
        self.held = false;
        self.lock.locked.store(false, Ordering::Release);
        hal::restore(self.saved);
    }
}

// `SpinLock` is `{ AtomicBool }`, so it derives `Send + Sync` on its own.

impl LockOps for SpinLock {
    type Guard<'lock> = SpinLockGuard<'lock>;

    fn lock(&self) -> Self::Guard<'_> {
        self.lock()
    }

    fn try_lock(&self) -> TryLockResult<Self::Guard<'_>> {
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
            crate::runtime_error!(RuntimeError::RecursiveLock);
        }
        self.saved = hal::acquire();
        self.lock.spin_acquire();
        self.held = true;
    }
}
