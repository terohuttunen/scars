//! Lock primitives that underlie the higher-level synchronization types in
//! [`crate::sync`].
//!
//! All locks here except [`SpinLock`] are per-core: each core has its own
//! nesting state and ceiling, and a lock acquired on one core does not
//! exclude another core. [`SpinLock`] excludes all cores by busy-waiting on
//! an atomic flag.
//!
//! Two shapes of lock are provided:
//!
//! - [`NestingLock`]: locks released in reverse acquisition order on the
//!   current core. [`InterruptLock`] masks all interrupts;
//!   [`PreemptLock`] prevents thread switching while leaving interrupts
//!   enabled.
//! - [`ScopedLock`]: per-resource locks whose guards may be dropped in any
//!   order. [`CeilingLock`] raises the active priority of the current core to
//!   the lock's ceiling so that threads or interrupts below the ceiling cannot
//!   run while the guard is held.
//!
//! Each nesting lock has an associated key token, used to access locked data
//! within the [`LockedCell`](crate::cell::LockedCell) and
//! [`LockedRefCell`](crate::cell::LockedRefCell) types.
//!
//! [`LockOps`] and [`NestingLock`] are sealed: the lock types of this
//! module implement them, and a type outside the crate implements
//! neither. The locked cells take a key, and
//! [`Guarded`](crate::sync::Guarded) a guard, as proof of exclusive
//! access to the data.
//!
//! # Cores
//!
//! Every per-core lock names its core in its type: [`PreemptLock<CORE>`],
//! [`InterruptLock<CORE>`] and [`CeilingLock<CEILING, CORE>`] check the
//! calling core once at entry, through a
//! [`CoreToken<CORE>`](crate::kernel::hal::CoreToken), and raise
//! `RuntimeError::WrongCore` on another core. The key carries the core in
//! its type, so a cell keyed by it is reached from the contexts of `CORE`
//! alone and needs no check of its own.
//!
//! The kernel's per-core objects hold their core at runtime and key their
//! cells by the crate-private erased forms `CorePreemptLock` and
//! `CoreInterruptLock`, whose `with` runs on the calling core and
//! excludes contexts on that core alone. Their key carries the core as a
//! field, and each such object checks every erased key it takes against
//! its own core with `key.check_core(self.core)`. The erased forms are
//! `!Send` and `!Sync`, and every cell keyed by one is `!Sync`: the object
//! holding it is shared through its own `unsafe impl`, which states how
//! the keys reach its cells.

pub mod ceiling_lock;
#[cfg(feature = "priority-inheritance")]
pub mod inheritance_lock;
pub mod interrupt_lock;
pub mod preempt_lock;
pub mod spinlock;

pub use ceiling_lock::{CeilingLock, RawCeilingLock};
#[cfg(feature = "priority-inheritance")]
pub(crate) use inheritance_lock::CoreInheritanceLock;
#[cfg(feature = "priority-inheritance")]
pub use inheritance_lock::InheritanceLock;
pub(crate) use interrupt_lock::CoreInterruptLock;
pub use interrupt_lock::{InterruptLock, InterruptLockKey};
pub(crate) use preempt_lock::{CorePreemptLock, CorePreemptLockKey};
pub use preempt_lock::{PreemptLock, PreemptLockKey};
pub use spinlock::SpinLock;

pub type LockResult<Guard> = Result<Guard, ()>;
pub type TryLockResult<Guard> = Result<Guard, TryLockError>;

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum TryLockError {
    WouldBlock,
}

mod sealed {
    /// Supertrait of [`LockOps`](super::LockOps) and
    /// [`NestingLock`](super::NestingLock), implemented by the lock types
    /// of `sync::lock`. A type outside the crate implements neither trait.
    pub trait Sealed {}
}

/// A type outside the crate implements neither `NestingLock` nor
/// `LockOps`.
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use scars::sync::lock::{NestingLock, TryLockError};
///
/// struct Unlocked;
///
/// impl NestingLock for Unlocked {
///     type Key<'guard> = ();
///
///     fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
///         f(())
///     }
///
///     fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
///         Ok(f(()))
///     }
///
///     unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {}
/// }
/// ```
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use scars::sync::lock::{LockOps, TryLockError};
///
/// struct Unlocked;
///
/// impl LockOps for Unlocked {
///     type Guard = ();
///
///     fn lock(&'static self) -> Self::Guard {}
///
///     fn try_lock(&'static self) -> Result<Self::Guard, TryLockError> {
///         Ok(())
///     }
/// }
/// ```
#[cfg(doctest)]
struct SealedLockTraits;

/// Manual release and re-acquisition of a guard, used by the condition
/// variables to drop a mutex across a wait. A guard may or may not
/// implement this trait, depending on the lock type.
///
/// `unlock` is idempotent with respect to `Drop`: a guard dropped after
/// `unlock` without an intervening `relock` does not release a second
/// time, so a caller may abandon a guard between the two.
///
/// `relock` re-acquires a guard that was unlocked. On a guard that still
/// holds the lock it raises `LockAlreadyHeld`.
pub trait Unlock {
    /// Release the lock this guard holds; a guard that holds none
    /// releases nothing.
    ///
    /// # Safety
    ///
    /// From the call until a [`relock`](Self::relock) of this guard
    /// returns, the caller reaches none of the data the lock protects:
    /// not through this guard, the `Guard` that holds it, or a reference
    /// taken from either before the call. The lock excludes no other
    /// context in that interval. A guard abandoned without `relock` gives
    /// no access again.
    unsafe fn unlock(&mut self);

    fn relock(&mut self);
}

/// Guard-scoped acquisition. The lock is `'static`: a held
/// [`CeilingLock`] or [`InheritanceLock`] is linked into its holder's
/// lock list until its guard releases it, and a guard may be forgotten.
pub trait LockOps: sealed::Sealed {
    // RAII-style lock guard that releases the lock when dropped. Guards
    // may be dropped in any order.
    type Guard;

    #[cfg_attr(feature = "track-locks", track_caller)]
    fn lock(&'static self) -> Self::Guard;

    #[cfg_attr(feature = "track-locks", track_caller)]
    fn try_lock(&'static self) -> Result<Self::Guard, TryLockError>;

    fn get_key<'guard>(_guard: &'guard Self::Guard) -> Self::Key<'guard>
    where
        Self: NestingLock,
    {
        unsafe { Self::get_key_unchecked() }
    }
}

pub trait ScopedLock: LockOps {
    // Const initializer.
    const DEFAULT: Self;
}

// A lock that can be acquired and released in a nested fashion. The lock is released
// in reverse order of acquisition.
pub trait NestingLock: sealed::Sealed + 'static {
    type Key<'guard>: Copy;

    #[cfg_attr(feature = "track-locks", track_caller)]
    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R;

    #[cfg_attr(feature = "track-locks", track_caller)]
    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError>;

    /// [`try_with`](Self::try_with) with the admission rule for kernel
    /// drain contexts (timer expiry and deferred-work dispatch). A
    /// drain acts on behalf of a waiter, not as a ceiling-protocol
    /// participant, so locks whose `try_with` rejects on the caller's
    /// priority override this to admit thread-priority ceilings; see
    /// `RawCeilingLock::kernel_try_acquire_nesting_lock`. Identical to
    /// `try_with` for the other lock types.
    fn kernel_try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    // Upcast a key from a longer lifetime to a shorter one.
    //
    // Needed because there is no way to control the variance of the associated
    // key type lifetime. Keys are covariant, i.e. Key<'long> can be used as Key<'short>.
    fn upcast_key<'short, 'long: 'short>(_key: Self::Key<'long>) -> Self::Key<'short> {
        unsafe { Self::get_key_unchecked() }
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a>;
}
