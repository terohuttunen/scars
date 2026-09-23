use super::{LockOps, NestingLock, ScopedLock, TryLockError, Unlock};
use crate::kernel::hal::{self, CoreId, CoreToken, acquire_local_lock, release_local_lock};
use crate::sync::atomic::{AtomicBool, Ordering};
use core::marker::PhantomData;
use core::pin::Pin;

/// CORE-erased interrupt-lock primitive. Mirrors
/// [`CoreInterruptLock<CORE>`] but stores the core affinity at
/// runtime (`pub core: u8`) instead of as a const generic.
///
/// Two complementary APIs:
///
/// - **Static**: [`InterruptLock::with`] / [`InterruptLock::try_with`]
///   take no instance; they acquire the *calling core's* interrupt
///   lock and yield an [`InterruptLockKey`] with `core =
///   CoreId::current()`. This is the nesting-lock-style API used by
///   `LockedCell<_, InterruptLock>` field types (e.g.
///   `EventTimer.pending`).
///
/// - **Instance**: [`InterruptLock::lock`] / [`InterruptLock::try_lock`]
///   act on an owned `InterruptLock` instance. They check
///   `CoreId::current() == self.core` before acquiring; the returned
///   [`InterruptLockGuard`] releases on drop.
pub struct InterruptLock {
    owned: AtomicBool,
    pub core: CoreId,
}

impl InterruptLock {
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

    pub fn lock(&self) -> InterruptLockGuard<'_> {
        hal::check_core(self.core);
        // `InterruptLock` is `Unpin`: it holds no address-sensitive
        // state, so the pinned receiver its internals take needs no
        // immovability proof.
        let this = Pin::new(self);
        unsafe { this.acquire_scoped_lock() };
        InterruptLockGuard {
            lock: this,
            _phantom: PhantomData,
        }
    }

    pub fn try_lock(&self) -> Result<InterruptLockGuard<'_>, TryLockError> {
        Ok(self.lock())
    }

    pub fn with<R>(f: impl FnOnce(InterruptLockKey<'_>) -> R) -> R {
        unsafe { acquire_interrupt_lock_inner() };
        let key = unsafe { InterruptLockKey::new(CoreId::current()) };
        let result = f(key);
        unsafe { release_interrupt_lock_inner() };
        result
    }

    pub fn try_with<R>(f: impl FnOnce(InterruptLockKey<'_>) -> R) -> Result<R, TryLockError> {
        Ok(Self::with(f))
    }

    /// Acquire the interrupt lock; trip `WrongCore` if
    /// `CoreId::current() != core`. Runtime-`CoreId` analog of
    /// [`CoreInterruptLock::<CORE>::with_core`], which takes a
    /// [`CoreToken<CORE>`] witness instead.
    pub fn with_core<R>(core: CoreId, f: impl FnOnce(InterruptLockKey<'_>) -> R) -> R {
        hal::check_core(core);
        Self::with(f)
    }

    /// Trait-shape variant of [`Self::with_core`]; always returns `Ok`.
    /// Wrong-core trips inside `with_core`, same as `with` / `try_with`.
    pub fn try_with_core<R>(
        core: CoreId,
        f: impl FnOnce(InterruptLockKey<'_>) -> R,
    ) -> Result<R, TryLockError> {
        Ok(Self::with_core(core, f))
    }
}

unsafe impl Send for InterruptLock {}
unsafe impl Sync for InterruptLock {}

impl LockOps for InterruptLock {
    type Guard<'lock> = InterruptLockGuard<'lock>;

    fn lock(&self) -> Self::Guard<'_> {
        self.lock()
    }

    fn try_lock(&self) -> Result<Self::Guard<'_>, TryLockError> {
        self.try_lock()
    }
}

impl ScopedLock for InterruptLock {
    const DEFAULT: Self = Self::new(CoreId::DEFAULT);
}

impl NestingLock for InterruptLock {
    type Key<'a> = InterruptLockKey<'a>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        unsafe { InterruptLockKey::new(CoreId::current()) }
    }
}

pub struct InterruptLockGuard<'lock> {
    lock: Pin<&'lock InterruptLock>,
    _phantom: PhantomData<*const ()>,
}

impl<'lock> Drop for InterruptLockGuard<'lock> {
    fn drop(&mut self) {
        unsafe {
            self.lock.release_scoped_lock();
        }
    }
}

impl<'lock> Unlock for InterruptLockGuard<'lock> {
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
pub struct InterruptLockKey<'lock> {
    pub core: CoreId,
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'lock> InterruptLockKey<'lock> {
    /// SAFETY: caller must hold the interrupt lock on `core`.
    #[inline(always)]
    pub unsafe fn new(core: CoreId) -> Self {
        InterruptLockKey {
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

    /// Re-type into a CORE-typed token; runtime check.
    #[inline(always)]
    pub fn lift<const CORE: CoreId>(self) -> CoreInterruptLockKey<'lock, CORE> {
        self.check_core(CORE);
        CoreInterruptLockKey {
            _private: PhantomData,
        }
    }
}

/// CORE-typed wrapper over [`InterruptLock`]. The static `CORE` const
/// generic is reflected at construction into the inner
/// `InterruptLock`'s runtime `core` field — `CoreInterruptLock::<CORE>::new()`
/// creates an `InterruptLock::new(CORE)`. All lock operations
/// delegate to the inner; the wrapper only adds the static
/// [`CoreToken<CORE>`] wrong-core check at the API entry.
#[repr(transparent)]
pub struct CoreInterruptLock<const CORE: CoreId = { CoreId::DEFAULT }> {
    inner: InterruptLock,
}

impl<const CORE: CoreId> CoreInterruptLock<CORE> {
    pub const fn new() -> CoreInterruptLock<CORE> {
        CoreInterruptLock {
            inner: InterruptLock::new(CORE),
        }
    }

    pub fn lock(&self) -> CoreInterruptLockGuard<'_, CORE> {
        let _core = CoreToken::<CORE>::current();
        self.lock_internal()
    }

    pub fn try_lock(&self) -> Result<CoreInterruptLockGuard<'_, CORE>, TryLockError> {
        Ok(self.lock())
    }

    pub fn lock_with_core<'k>(
        &'k self,
        _core: &'k CoreToken<'_, CORE>,
    ) -> CoreInterruptLockGuard<'k, CORE> {
        self.lock_internal()
    }

    pub fn try_lock_with_core<'k>(
        &'k self,
        _core: &'k CoreToken<'_, CORE>,
    ) -> Result<CoreInterruptLockGuard<'k, CORE>, TryLockError> {
        Ok(self.lock_internal())
    }

    fn lock_internal(&self) -> CoreInterruptLockGuard<'_, CORE> {
        let inner = unsafe { Pin::new_unchecked(&self.inner) };
        unsafe { inner.acquire_scoped_lock() };
        CoreInterruptLockGuard {
            lock: inner,
            _phantom: PhantomData,
        }
    }

    pub fn with<R>(f: impl FnOnce(CoreInterruptLockKey<'_, CORE>) -> R) -> R {
        let core = CoreToken::<CORE>::current();
        Self::with_core(&core, f)
    }

    pub fn try_with<R>(
        f: impl FnOnce(CoreInterruptLockKey<'_, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        let core = CoreToken::<CORE>::current();
        Self::try_with_core(&core, f)
    }

    pub fn with_core<'k, R>(
        _core: &'k CoreToken<'_, CORE>,
        f: impl FnOnce(CoreInterruptLockKey<'k, CORE>) -> R,
    ) -> R {
        unsafe { acquire_interrupt_lock_inner() };
        let key = unsafe { CoreInterruptLockKey::new() };
        let result = f(key);
        unsafe { release_interrupt_lock_inner() };
        result
    }

    pub fn try_with_core<'k, R>(
        _core: &'k CoreToken<'_, CORE>,
        f: impl FnOnce(CoreInterruptLockKey<'k, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        Ok(Self::with_core(_core, f))
    }
}

// Non-generic helpers shared by `CoreInterruptLock<CORE>::with_core`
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

impl<const CORE: CoreId> LockOps for CoreInterruptLock<CORE> {
    type Guard<'lock> = CoreInterruptLockGuard<'lock, CORE>;

    fn lock(&self) -> Self::Guard<'_> {
        self.lock()
    }

    fn try_lock(&self) -> Result<Self::Guard<'_>, TryLockError> {
        self.try_lock()
    }
}

impl<const CORE: CoreId> ScopedLock for CoreInterruptLock<CORE> {
    const DEFAULT: Self = Self::new();
}

impl<const CORE: CoreId> NestingLock for CoreInterruptLock<CORE> {
    type Key<'a> = CoreInterruptLockKey<'a, CORE>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        unsafe { CoreInterruptLockKey::new() }
    }
}

pub struct CoreInterruptLockGuard<'lock, const CORE: CoreId = { CoreId::DEFAULT }> {
    // Holds the inner `InterruptLock` directly so Drop can delegate to
    // its `release_scoped_lock`; the const `CORE` parameter stays only
    // as a type-level witness that the guard came from a CORE-typed
    // entry point.
    lock: Pin<&'lock InterruptLock>,
    _phantom: PhantomData<*const ()>,
}

impl<'lock, const CORE: CoreId> Drop for CoreInterruptLockGuard<'lock, CORE> {
    fn drop(&mut self) {
        unsafe {
            self.lock.release_scoped_lock();
        }
    }
}

impl<'lock, const CORE: CoreId> Unlock for CoreInterruptLockGuard<'lock, CORE> {
    unsafe fn unlock(&mut self) {
        unsafe {
            self.lock.release_scoped_lock();
        }
    }

    fn relock(&mut self) {
        // Re-acquire in place; see `InterruptLockGuard::relock`.
        unsafe { self.lock.acquire_scoped_lock() };
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CoreInterruptLockKey<'lock, const CORE: CoreId = { CoreId::DEFAULT }> {
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'lock, const CORE: CoreId> CoreInterruptLockKey<'lock, CORE> {
    /// Creates an interrupt lock token.
    #[inline(always)]
    pub unsafe fn new() -> Self {
        CoreInterruptLockKey {
            _private: PhantomData,
        }
    }

    /// A held interrupt lock proves the holder is executing on core `CORE`.
    #[inline(always)]
    pub fn as_core_token(&self) -> &CoreToken<'lock, CORE> {
        unsafe { &*(self as *const Self as *const CoreToken<'lock, CORE>) }
    }

    /// Type-erase the static `CORE` into a runtime field. The returned
    /// [`InterruptLockKey`] carries `core = CORE`.
    #[inline(always)]
    pub fn erase(self) -> InterruptLockKey<'lock> {
        InterruptLockKey {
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

        InterruptLock::with(|_| {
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

        InterruptLock::with(|_| {
            assert!(!interrupt_status(), "lock must mask interrupts");
        });

        assert!(interrupt_status(), "release must unmask again");
        crate::khal::set_interrupts_enabled(false);
    }

    /// Only the release that drops nesting to zero restores.
    #[test_case]
    fn nested_release_restores_at_depth_zero() {
        // SAFETY: paired with the release at the end of the test.
        unsafe { acquire_local_lock() };

        InterruptLock::with(|_| {
            InterruptLock::with(|_| {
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

        let lock = InterruptLock::new(CoreId::current());
        let first = lock.lock();
        // SAFETY: paired with the release below.
        unsafe { acquire_local_lock() };
        drop(first);
        assert!(!interrupt_status(), "an open mask was released");
        // SAFETY: pairs with the acquisition above.
        unsafe { release_local_lock() };

        assert!(interrupt_status(), "the last release must unmask");
        crate::khal::set_interrupts_enabled(false);
    }
}
