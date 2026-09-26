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
//!   current core. [`CoreInterruptLock`] masks all interrupts;
//!   [`CorePreemptLock`] prevents thread switching while leaving interrupts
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
//! # Cores
//!
//! Every per-core lock comes in two forms with one rule for the core:
//!
//! - The `Core`-typed form ([`CorePreemptLock<CORE>`],
//!   [`CoreInterruptLock<CORE>`], [`CoreCeilingLock<CEILING, CORE>`])
//!   checks the calling core once at entry, through a
//!   [`CoreToken<CORE>`](crate::kernel::hal::CoreToken); its key carries
//!   the core in its type, and a cell keyed by it needs no check of its
//!   own.
//! - The erased form ([`PreemptLock`], [`InterruptLock`],
//!   [`CeilingLock<CEILING>`]) stores the core at runtime. An
//!   [`InterruptLock`] or [`CeilingLock<CEILING>`] instance (`lock`,
//!   `try_lock`) checks it against the calling core; `with_core` /
//!   `try_with_core` check the calling core against their `core`
//!   argument, without an instance; `with` runs on the calling core and
//!   excludes contexts on that core alone.
//!   Its key carries `core` as a field, and an object bound to a core
//!   checks every erased key it takes with `key.check_core(self.core)`.
//!   The typed key converts with `erase()`, the erased key with
//!   `lift::<CORE>()`.
//!
//! Each check raises `RuntimeError::WrongCore`.

pub mod ceiling_lock;
#[cfg(feature = "priority-inheritance")]
pub mod inheritance_lock;
pub mod interrupt_lock;
pub mod preempt_lock;
pub mod spinlock;

pub use ceiling_lock::{CeilingLock, CoreCeilingLock, RawCeilingLock};
#[cfg(feature = "priority-inheritance")]
pub use inheritance_lock::{CoreInheritanceLock, InheritanceLock};
pub use interrupt_lock::{CoreInterruptLock, InterruptLock, InterruptLockKey};
pub use preempt_lock::{CorePreemptLock, PreemptLock, PreemptLockKey};
pub use spinlock::SpinLock;

pub type LockResult<Guard> = Result<Guard, ()>;
pub type TryLockResult<Guard> = Result<Guard, TryLockError>;

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum TryLockError {
    WouldBlock,
}

/// Manual release and re-acquisition of a guard, used by the condition
/// variables to drop a mutex across a wait. A guard may or may not
/// implement this trait, depending on the lock type.
///
/// `unlock` is idempotent with respect to `Drop`: a guard dropped after
/// `unlock` without an intervening `relock` does not release a second
/// time, so a caller may abandon a guard between the two. Releasing a
/// lock held by another owner raises `LockOwnerViolation`.
///
/// `relock` re-acquires a guard that was unlocked. On a guard that still
/// holds the lock it raises `RecursiveLock`.
pub trait Unlock {
    unsafe fn unlock(&mut self);

    fn relock(&mut self);
}

pub trait LockOps {
    // RAII-style lock guard that releases the lock when dropped. Guards
    // may be dropped in any order.
    type Guard<'lock>
    where
        Self: 'lock;

    fn lock(&self) -> Self::Guard<'_>;

    fn try_lock(&self) -> Result<Self::Guard<'_>, TryLockError>;

    fn get_key<'guard, 'lock: 'guard>(_guard: &'guard Self::Guard<'lock>) -> Self::Key<'guard>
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
pub trait NestingLock {
    type Key<'guard>: Copy;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R;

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
