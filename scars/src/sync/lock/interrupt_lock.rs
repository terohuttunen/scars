use super::{LockOps, NestingLock, ScopedLock, TryLockError, Unlock};
use crate::kernel::hal::{self, CoreId, CoreToken, acquire_local_lock, release_local_lock};
use crate::sync::atomic::{AtomicBool, Ordering};
use core::marker::PhantomData;
use core::pin::Pin;

/// CORE-erased interrupt-lock primitive. The core affinity is stored at
/// runtime, in `core`.
///
/// Two complementary APIs:
///
/// - **Static**: [`CoreInterruptLock::with`] / [`CoreInterruptLock::try_with`]
///   take no instance; they acquire the *calling core's* interrupt
///   lock and yield an [`CoreInterruptLockKey`] with `core =
///   CoreId::current()`. This is the nesting-lock-style API used by
///   `LockedCell<_, CoreInterruptLock>` field types (e.g.
///   `EventTimer.pending`).
///
/// - **Instance**: [`CoreInterruptLock::lock`] / [`CoreInterruptLock::try_lock`]
///   act on an owned `CoreInterruptLock` instance. They check
///   `CoreId::current() == self.core` before acquiring; the returned
///   [`CoreInterruptLockGuard`] releases on drop.
pub(crate) struct CoreInterruptLock {
    owned: AtomicBool,
    pub core: CoreId,
}

impl CoreInterruptLock {
    pub const fn new(core: CoreId) -> Self {
        Self {
            owned: AtomicBool::new(false),
            core,
        }
    }

    // SAFETY: caller must pair with `release_scoped_lock`.
    unsafe fn acquire_scoped_lock(self: Pin<&Self>) {
        unsafe { acquire_interrupt_lock_inner() };
        if self.owned.swap(true, Ordering::Relaxed) {
            crate::runtime_error!(RuntimeError::RecursiveLock);
        }
    }

    unsafe fn release_scoped_lock(self: Pin<&Self>) {
        if self.owned.swap(false, Ordering::Relaxed) {
            unsafe { release_interrupt_lock_inner() };
        }
    }

    pub fn lock(&self) -> CoreInterruptLockGuard<'_> {
        hal::check_core(self.core);
        // `CoreInterruptLock` is `Unpin`: it holds no address-sensitive
        // state, so the pinned receiver its internals take needs no
        // immovability proof.
        let this = Pin::new(self);
        unsafe { this.acquire_scoped_lock() };
        CoreInterruptLockGuard {
            lock: this,
            _phantom: PhantomData,
        }
    }

    pub fn try_lock(&self) -> Result<CoreInterruptLockGuard<'_>, TryLockError> {
        Ok(self.lock())
    }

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

unsafe impl Send for CoreInterruptLock {}
unsafe impl Sync for CoreInterruptLock {}

impl LockOps for CoreInterruptLock {
    type Guard<'lock> = CoreInterruptLockGuard<'lock>;

    fn lock(&self) -> Self::Guard<'_> {
        self.lock()
    }

    fn try_lock(&self) -> Result<Self::Guard<'_>, TryLockError> {
        self.try_lock()
    }
}

impl ScopedLock for CoreInterruptLock {
    const DEFAULT: Self = Self::new(CoreId::DEFAULT);
}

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

pub(crate) struct CoreInterruptLockGuard<'lock> {
    lock: Pin<&'lock CoreInterruptLock>,
    _phantom: PhantomData<*const ()>,
}

impl<'lock> Drop for CoreInterruptLockGuard<'lock> {
    fn drop(&mut self) {
        unsafe {
            self.lock.release_scoped_lock();
        }
    }
}

impl<'lock> Unlock for CoreInterruptLockGuard<'lock> {
    unsafe fn unlock(&mut self) {
        unsafe {
            self.lock.release_scoped_lock();
        }
    }

    fn relock(&mut self) {
        // Re-acquire in place: `Drop` still performs the release, so
        // this must not mint a second guard.
        unsafe { self.lock.acquire_scoped_lock() };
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

    /// Raises [`WrongCore`](crate::kernel::RuntimeError::WrongCore) unless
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
/// [`try_lock_with_core`](Self::try_lock_with_core) take that token.
#[repr(transparent)]
pub struct InterruptLock<const CORE: CoreId = { CoreId::DEFAULT }> {
    inner: CoreInterruptLock,
}

impl<const CORE: CoreId> InterruptLock<CORE> {
    pub const fn new() -> InterruptLock<CORE> {
        InterruptLock {
            inner: CoreInterruptLock::new(CORE),
        }
    }

    pub fn lock(&self) -> InterruptLockGuard<'_, CORE> {
        let _core = CoreToken::<CORE>::current();
        self.lock_internal()
    }

    pub fn try_lock(&self) -> Result<InterruptLockGuard<'_, CORE>, TryLockError> {
        Ok(self.lock())
    }

    pub fn lock_with_core<'k>(
        &'k self,
        _core: &'k CoreToken<'_, CORE>,
    ) -> InterruptLockGuard<'k, CORE> {
        self.lock_internal()
    }

    pub fn try_lock_with_core<'k>(
        &'k self,
        _core: &'k CoreToken<'_, CORE>,
    ) -> Result<InterruptLockGuard<'k, CORE>, TryLockError> {
        Ok(self.lock_internal())
    }

    fn lock_internal(&self) -> InterruptLockGuard<'_, CORE> {
        let inner = unsafe { Pin::new_unchecked(&self.inner) };
        unsafe { inner.acquire_scoped_lock() };
        InterruptLockGuard {
            lock: inner,
            _phantom: PhantomData,
        }
    }

    pub fn with<R>(f: impl FnOnce(InterruptLockKey<'_, CORE>) -> R) -> R {
        let core = CoreToken::<CORE>::current();
        Self::with_core(&core, f)
    }

    pub fn try_with<R>(f: impl FnOnce(InterruptLockKey<'_, CORE>) -> R) -> Result<R, TryLockError> {
        let core = CoreToken::<CORE>::current();
        Self::try_with_core(&core, f)
    }

    pub fn with_core<'k, R>(
        _core: &'k CoreToken<'_, CORE>,
        f: impl FnOnce(InterruptLockKey<'k, CORE>) -> R,
    ) -> R {
        unsafe { acquire_interrupt_lock_inner() };
        let key = unsafe { InterruptLockKey::new() };
        let result = f(key);
        unsafe { release_interrupt_lock_inner() };
        result
    }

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

impl<const CORE: CoreId> LockOps for InterruptLock<CORE> {
    type Guard<'lock> = InterruptLockGuard<'lock, CORE>;

    fn lock(&self) -> Self::Guard<'_> {
        self.lock()
    }

    fn try_lock(&self) -> Result<Self::Guard<'_>, TryLockError> {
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

pub struct InterruptLockGuard<'lock, const CORE: CoreId = { CoreId::DEFAULT }> {
    // Holds the inner `CoreInterruptLock` directly so Drop can delegate to
    // its `release_scoped_lock`; the const `CORE` parameter stays only
    // as a type-level witness that the guard came from a CORE-typed
    // entry point.
    lock: Pin<&'lock CoreInterruptLock>,
    _phantom: PhantomData<*const ()>,
}

impl<'lock, const CORE: CoreId> Drop for InterruptLockGuard<'lock, CORE> {
    fn drop(&mut self) {
        unsafe {
            self.lock.release_scoped_lock();
        }
    }
}

impl<'lock, const CORE: CoreId> Unlock for InterruptLockGuard<'lock, CORE> {
    unsafe fn unlock(&mut self) {
        unsafe {
            self.lock.release_scoped_lock();
        }
    }

    fn relock(&mut self) {
        // Re-acquire in place; see `CoreInterruptLockGuard::relock`.
        unsafe { self.lock.acquire_scoped_lock() };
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

        let lock = CoreInterruptLock::new(CoreId::current());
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
