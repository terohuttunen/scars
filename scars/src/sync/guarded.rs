use crate::sync::{LockOps, ScopedLock, TryLockResult};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};

pub struct Guarded<T: ?Sized, L: LockOps> {
    lock: L,
    data: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send, L: LockOps + Send> Send for Guarded<T, L> {}
// SAFETY: a guard of `L` excludes every other context from the value,
// and `L: Sync` makes that exclusion hold for the contexts sharing the
// `Guarded`. The guard hands out `&mut T`, hence `T: Send`.
unsafe impl<T: ?Sized + Send, L: LockOps + Sync> Sync for Guarded<T, L> {}

impl<T, L: ScopedLock> Guarded<T, L> {
    #[inline(always)]
    pub const fn new(t: T) -> Guarded<T, L> {
        Guarded {
            lock: L::DEFAULT,
            data: UnsafeCell::new(t),
        }
    }
}

impl<T: ?Sized, L: LockOps> Guarded<T, L> {
    /// Acquire `L`; the guard reaches the value until it drops. The
    /// `Guarded` is `'static`, as [`LockOps`] takes the lock. One in a
    /// local does not lock:
    ///
    /// ```compile_fail,E0597
    /// #![no_std]
    /// #![no_main]
    ///
    /// use scars::sync::{Guarded, SpinLock};
    ///
    /// #[unsafe(no_mangle)]
    /// fn build() {
    ///     let guarded: Guarded<u32, SpinLock> = Guarded::new(0);
    ///     let _guard = guarded.lock();
    /// }
    /// ```
    #[inline(always)]
    pub fn lock(&'static self) -> Guard<'static, T, L> {
        Guard {
            guard: self.lock.lock(),
            data: &self.data,
        }
    }

    /// Acquire without blocking. Returns [`TryLockError::WouldBlock`]
    /// if `L` is held. Locks whose acquisition cannot block — the
    /// ceiling and interrupt locks, where the protocol precludes
    /// contention — always return `Ok`.
    ///
    /// [`TryLockError::WouldBlock`]: crate::sync::TryLockError::WouldBlock
    #[inline(always)]
    pub fn try_lock(&'static self) -> TryLockResult<Guard<'static, T, L>> {
        Ok(Guard {
            guard: self.lock.try_lock()?,
            data: &self.data,
        })
    }

    #[inline(always)]
    pub fn unlock(guard: Guard<'_, T, L>) {
        drop(guard)
    }
}

#[inline(always)]
pub(crate) fn guard_raw<'a, 'b, T: ?Sized, L: LockOps>(
    guard: &'b mut Guard<'a, T, L>,
) -> &'b mut L::Guard<'a> {
    &mut guard.guard
}

pub struct Guard<'a, T: ?Sized + 'a, L: LockOps + 'a> {
    guard: L::Guard<'a>,
    data: &'a UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Sync, L: LockOps> Sync for Guard<'_, T, L> {}

impl<'a, T: ?Sized, L: LockOps> Deref for Guard<'a, T, L> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.data.get() }
    }
}

impl<'a, T: ?Sized, L: LockOps> DerefMut for Guard<'a, T, L> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.data.get() }
    }
}
