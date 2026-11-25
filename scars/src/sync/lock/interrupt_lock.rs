use super::{LockOps, NestingLock, ScopedLock, TryLockError, Unlock};
use crate::kernel::hal::{self, CoreId, CoreToken, acquire_local_lock, release_local_lock};
#[cfg(feature = "track-locks")]
use crate::kernel::lock_tracking::{self, LockKind, TrackingSlot};
#[cfg(feature = "track-locks")]
use crate::priority::PriorityOpt;
use crate::sync::atomic::{AtomicBool, Ordering};
use core::marker::PhantomData;

/// CORE-erased interrupt-lock key type, for the cells of the kernel's
/// per-core objects. [`CoreInterruptLock::with`] /
/// [`CoreInterruptLock::try_with`] acquire the calling core's interrupt
/// lock and yield a [`CoreInterruptLockKey`] with
/// `core = CoreId::current()`; [`with_core`](Self::with_core) checks the
/// calling core against its `core` argument before acquiring.
///
/// `!Send` and `!Sync`, and every cell keyed by it is `!Sync`: the
/// object holding such a cell is shared through its own `unsafe impl`,
/// which states how a key reaches the cell only on the object's core.
pub(crate) struct CoreInterruptLock {
    _not_send_sync: PhantomData<*const ()>,
}

impl CoreInterruptLock {
    pub fn with<R>(f: impl FnOnce(CoreInterruptLockKey<'_>) -> R) -> R {
        unsafe { acquire_interrupt_lock_inner() };
        let key = unsafe { CoreInterruptLockKey::new(CoreId::current()) };
        let result = f(key);
        unsafe { release_interrupt_lock_inner() };
        result
    }

    pub fn try_with<R>(f: impl FnOnce(CoreInterruptLockKey<'_>) -> R) -> Result<R, TryLockError> {
        Ok(Self::with(f))
    }

    /// Acquire the interrupt lock; trip `WrongCore` if
    /// `CoreId::current() != core`. Runtime-`CoreId` analog of
    /// [`InterruptLock::<CORE>::with_core`], which takes a
    /// [`CoreToken<CORE>`] witness instead.
    pub fn with_core<R>(core: CoreId, f: impl FnOnce(CoreInterruptLockKey<'_>) -> R) -> R {
        hal::check_core(core);
        Self::with(f)
    }
}

impl super::sealed::Sealed for CoreInterruptLock {}

impl NestingLock for CoreInterruptLock {
    type Key<'a> = CoreInterruptLockKey<'a>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        unsafe { CoreInterruptLockKey::new(CoreId::current()) }
    }
}

/// CORE-erased interrupt-lock proof token. Carries the originating
/// core id as a runtime field.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CoreInterruptLockKey<'lock> {
    pub core: CoreId,
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'lock> CoreInterruptLockKey<'lock> {
    /// SAFETY: caller must hold the interrupt lock on `core`.
    #[inline(always)]
    pub unsafe fn new(core: CoreId) -> Self {
        CoreInterruptLockKey {
            core,
            _private: PhantomData,
        }
    }

    /// Raises [`WrongCore`](crate::fault::RuntimeError::WrongCore) unless
    /// the key's core is `owner`. An object bound to a core checks every
    /// erased key it takes against its own core with this.
    #[inline(always)]
    pub fn check_core(&self, owner: CoreId) {
        if self.core != owner {
            crate::runtime_error!(RuntimeError::WrongCore);
        }
    }
}

/// Interrupt lock of core `CORE`: masks every interrupt on that core.
/// [`with`](Self::with) / [`try_with`](Self::try_with) and an
/// instance's [`lock`](Self::lock) / [`try_lock`](Self::try_lock) check
/// the calling core against `CORE` through a [`CoreToken<CORE>`] and
/// raise `WrongCore` on another core; [`with_core`](Self::with_core),
/// [`try_with_core`](Self::try_with_core),
/// [`lock_with_core`](Self::lock_with_core) and
/// [`try_lock_with_core`](Self::try_lock_with_core) take that token. A
/// guard that an interrupt or event handler holds at its return raises
/// `LockHeldAtHandlerReturn`.
pub struct InterruptLock<const CORE: CoreId = { CoreId::DEFAULT }> {
    /// Set while a guard holds the lock. Swapped by `acquire_scoped_lock`
    /// and `release_scoped_lock` on `CORE` alone, with its interrupts
    /// masked, so `Relaxed` suffices.
    owned: AtomicBool,
}

impl<const CORE: CoreId> InterruptLock<CORE> {
    pub const fn new() -> InterruptLock<CORE> {
        InterruptLock {
            owned: AtomicBool::new(false),
        }
    }

    /// Mask interrupts and mark the lock held. Raises `LockAlreadyHeld` when
    /// a guard holds it already.
    ///
    /// # Safety
    /// On `CORE`; paired with one `release_scoped_lock`.
    unsafe fn acquire_scoped_lock(&self) {
        // SAFETY: the caller's pairing, through `release_scoped_lock`.
        unsafe { acquire_interrupt_lock_inner() };
        if self.owned.swap(true, Ordering::Relaxed) {
            crate::runtime_error!(RuntimeError::LockAlreadyHeld);
        }
    }

    /// Release a held lock; a lock no guard holds is left alone.
    ///
    /// # Safety
    /// On `CORE`, the core of the acquisition.
    unsafe fn release_scoped_lock(&self) {
        if self.owned.swap(false, Ordering::Relaxed) {
            // SAFETY: pairs with the acquisition that set `owned`.
            unsafe { release_interrupt_lock_inner() };
        }
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn lock(&self) -> InterruptLockGuard<'_, CORE> {
        let _core = CoreToken::<CORE>::current();
        self.lock_internal()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_lock(&self) -> Result<InterruptLockGuard<'_, CORE>, TryLockError> {
        Ok(self.lock())
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn lock_with_core<'k>(
        &'k self,
        _core: &'k CoreToken<'_, CORE>,
    ) -> InterruptLockGuard<'k, CORE> {
        self.lock_internal()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_lock_with_core<'k>(
        &'k self,
        _core: &'k CoreToken<'_, CORE>,
    ) -> Result<InterruptLockGuard<'k, CORE>, TryLockError> {
        Ok(self.lock_internal())
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    fn lock_internal(&self) -> InterruptLockGuard<'_, CORE> {
        // SAFETY: every caller proved the calling core is `CORE`; the
        // guard's release pairs with the acquisition.
        unsafe { self.acquire_scoped_lock() };
        #[cfg(feature = "track-locks")]
        let location = core::panic::Location::caller();
        InterruptLockGuard {
            lock: self,
            held: true,
            #[cfg(feature = "track-locks")]
            tracking: lock_tracking::track_guard(
                LockKind::Interrupt,
                self as *const _ as usize,
                location,
            ),
            #[cfg(feature = "track-locks")]
            location,
            _phantom: PhantomData,
        }
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with<R>(f: impl FnOnce(InterruptLockKey<'_, CORE>) -> R) -> R {
        let core = CoreToken::<CORE>::current();
        Self::with_core(&core, f)
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_with<R>(f: impl FnOnce(InterruptLockKey<'_, CORE>) -> R) -> Result<R, TryLockError> {
        let core = CoreToken::<CORE>::current();
        Self::try_with_core(&core, f)
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with_core<'k, R>(
        _core: &'k CoreToken<'_, CORE>,
        f: impl FnOnce(InterruptLockKey<'k, CORE>) -> R,
    ) -> R {
        unsafe { acquire_interrupt_lock_inner() };
        #[cfg(feature = "track-locks")]
        let tracking = lock_tracking::track_section(LockKind::Interrupt, PriorityOpt::none());
        let key = unsafe { InterruptLockKey::new() };
        let result = f(key);
        #[cfg(feature = "track-locks")]
        lock_tracking::untrack(tracking);
        unsafe { release_interrupt_lock_inner() };
        result
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_with_core<'k, R>(
        _core: &'k CoreToken<'_, CORE>,
        f: impl FnOnce(InterruptLockKey<'k, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        Ok(Self::with_core(_core, f))
    }
}

// Non-generic helpers shared by `InterruptLock<CORE>::with_core`
// and the spin locks: one copy of the body regardless of NUM_CORES,
// and out of line, so a lock section costs two calls where inlining
// the khal's local lock would cost its nesting update per section.

/// Take the khal's local lock, masking interrupts on the calling core.
/// The core's interrupt locks, spin locks and every other holder of the
/// local lock share its nesting; the last release on the core restores
/// the state from before the first acquisition, whatever order the
/// holders release in.
///
/// # Safety
/// Paired with one `release_interrupt_lock_inner` on the same core.
#[inline(never)]
pub(super) unsafe fn acquire_interrupt_lock_inner() {
    // SAFETY: the caller's pairing, with `release_interrupt_lock_inner`.
    unsafe { acquire_local_lock() };
}

/// Release one acquisition of the khal's local lock; see
/// `acquire_interrupt_lock_inner`.
///
/// # Safety
/// Pairs with a preceding `acquire_interrupt_lock_inner` on the same
/// core.
#[inline(never)]
pub(super) unsafe fn release_interrupt_lock_inner() {
    // SAFETY: the caller's pairing, with `acquire_interrupt_lock_inner`.
    unsafe { release_local_lock() };
}

impl<const CORE: CoreId> super::sealed::Sealed for InterruptLock<CORE> {}

impl<const CORE: CoreId> LockOps for InterruptLock<CORE> {
    type Guard = InterruptLockGuard<'static, CORE>;

    fn lock(&'static self) -> Self::Guard {
        self.lock()
    }

    fn try_lock(&'static self) -> Result<Self::Guard, TryLockError> {
        self.try_lock()
    }
}

impl<const CORE: CoreId> ScopedLock for InterruptLock<CORE> {
    const DEFAULT: Self = Self::new();
}

impl<const CORE: CoreId> NestingLock for InterruptLock<CORE> {
    type Key<'a> = InterruptLockKey<'a, CORE>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        unsafe { InterruptLockKey::new() }
    }
}

/// Holds an [`InterruptLock`]; releases it on drop. `!Send` and
/// `!Sync`: the release runs on `CORE`.
pub struct InterruptLockGuard<'lock, const CORE: CoreId = { CoreId::DEFAULT }> {
    lock: &'lock InterruptLock<CORE>,
    /// Whether this guard holds the lock. `Unlock::unlock` clears it, so
    /// a later `Drop` releases nothing; the guard's own context may hold
    /// the lock again through another guard by then.
    held: bool,
    /// The guard's slot in its context's lock tracker, while `held`.
    #[cfg(feature = "track-locks")]
    tracking: TrackingSlot,
    /// The call that took the lock, which `relock` records again.
    #[cfg(feature = "track-locks")]
    location: &'static core::panic::Location<'static>,
    _phantom: PhantomData<*const ()>,
}

impl<'lock, const CORE: CoreId> Drop for InterruptLockGuard<'lock, CORE> {
    fn drop(&mut self) {
        if self.held {
            #[cfg(feature = "track-locks")]
            lock_tracking::untrack(self.tracking);
            // SAFETY: the guard is `!Send`, so this runs on `CORE`.
            unsafe { self.lock.release_scoped_lock() };
        }
    }
}

impl<'lock, const CORE: CoreId> Unlock for InterruptLockGuard<'lock, CORE> {
    unsafe fn unlock(&mut self) {
        if self.held {
            self.held = false;
            #[cfg(feature = "track-locks")]
            lock_tracking::untrack(self.tracking);
            // SAFETY: as in `drop`.
            unsafe { self.lock.release_scoped_lock() };
        }
    }

    fn relock(&mut self) {
        if self.held {
            crate::runtime_error!(RuntimeError::LockAlreadyHeld);
        }
        // Re-acquire in place: `Drop` still performs the release, so
        // this must not mint a second guard.
        // SAFETY: as in `drop`; the guard's release pairs with it.
        unsafe { self.lock.acquire_scoped_lock() };
        #[cfg(feature = "track-locks")]
        {
            self.tracking = lock_tracking::track_guard(
                LockKind::Interrupt,
                self.lock as *const _ as usize,
                self.location,
            );
        }
        self.held = true;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InterruptLockKey<'lock, const CORE: CoreId = { CoreId::DEFAULT }> {
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'lock, const CORE: CoreId> InterruptLockKey<'lock, CORE> {
    /// Creates an interrupt lock token.
    #[inline(always)]
    pub unsafe fn new() -> Self {
        InterruptLockKey {
            _private: PhantomData,
        }
    }

    /// A held interrupt lock proves the holder is executing on core `CORE`.
    #[inline(always)]
    pub fn as_core_token(&self) -> &CoreToken<'lock, CORE> {
        unsafe { &*(self as *const Self as *const CoreToken<'lock, CORE>) }
    }

    /// Type-erase the static `CORE` into a runtime field. The returned
    /// [`CoreInterruptLockKey`] carries `core = CORE`.
    #[inline(always)]
    pub(crate) fn erase(self) -> CoreInterruptLockKey<'lock> {
        CoreInterruptLockKey {
            core: CORE,
            _private: PhantomData,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::hal::interrupt_status;

    /// A lock taken inside an already-masked region leaves it masked.
    #[test_case]
    fn release_restores_masked_state() {
        // SAFETY: paired with the release at the end of the test.
        unsafe { acquire_local_lock() };
        assert!(!interrupt_status());

        CoreInterruptLock::with(|_| {
            assert!(!interrupt_status());
        });

        assert!(!interrupt_status(), "release unmasked a masked region");
        // SAFETY: pairs with the acquisition at the start of the test.
        unsafe { release_local_lock() };
    }

    #[cfg(feature = "khal-test")]
    #[test_case]
    fn release_restores_unmasked_state() {
        crate::khal::set_interrupts_enabled(true);
        assert!(interrupt_status());

        CoreInterruptLock::with(|_| {
            assert!(!interrupt_status(), "lock must mask interrupts");
        });

        assert!(interrupt_status(), "release must unmask again");
    }

    /// Only the release that drops nesting to zero restores.
    #[test_case]
    fn nested_release_restores_at_depth_zero() {
        // SAFETY: paired with the release at the end of the test.
        unsafe { acquire_local_lock() };

        CoreInterruptLock::with(|_| {
            CoreInterruptLock::with(|_| {
                assert!(!interrupt_status());
            });
            assert!(!interrupt_status(), "inner release unmasked");
        });

        assert!(!interrupt_status(), "release unmasked a masked region");
        // SAFETY: pairs with the acquisition at the start of the test.
        unsafe { release_local_lock() };
    }

    /// Masks released out of order keep interrupts masked until the
    /// last release.
    #[cfg(feature = "khal-test")]
    #[test_case]
    fn out_of_order_release_restores_at_the_last() {
        crate::khal::set_interrupts_enabled(true);

        let lock: InterruptLock = InterruptLock::new();
        let first = lock.lock();
        // SAFETY: paired with the release below.
        unsafe { acquire_local_lock() };
        drop(first);
        assert!(!interrupt_status(), "an open mask was released");
        // SAFETY: pairs with the acquisition above.
        unsafe { release_local_lock() };

        assert!(interrupt_status(), "the last release must unmask");
    }
}
