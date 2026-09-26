//! Synchronization primitives.
//!
//! Low-level per-core lock primitives live in [`lock`] and are re-exported
//! here for convenience. Higher-level primitives — [`Mutex`], [`Channel`],
//! [`Condvar`], [`Once`], [`OnceLock`] — are built on top of
//! those locks.
//!
//! See [`lock`] for the distinction between nesting and scoped locks and
//! their key-token model.

#[cfg(feature = "async")]
pub mod async_channel;
#[cfg(feature = "async")]
pub mod async_condvar;
#[cfg(feature = "async")]
pub mod async_mutex;
#[cfg(feature = "multithreading")]
pub mod channel;
#[cfg(feature = "raii-locks")]
pub mod condvar;
pub mod fifo;
#[cfg(feature = "raii-locks")]
pub mod guarded;
pub mod lock;
#[cfg(feature = "raii-locks")]
pub mod mutex;
#[cfg(feature = "multithreading")]
pub mod notify;
pub mod once;
pub mod once_lock;
pub mod protected;
#[cfg(feature = "multithreading")]
pub mod rendezvous;
#[cfg(feature = "multithreading")]
pub mod semaphore;

#[cfg(feature = "async")]
pub use async_channel::AsyncChannel;
#[cfg(feature = "async")]
pub use async_condvar::AsyncCondvar;
#[cfg(feature = "async")]
pub use async_mutex::{AsyncMutex, AsyncMutexGuard};
#[cfg(feature = "raii-locks")]
pub use condvar::{CeilingCondvar, Condvar, InterruptCondvar};
#[cfg(feature = "raii-locks")]
pub use guarded::{Guard, Guarded};
#[cfg(all(feature = "priority-inheritance", feature = "raii-locks"))]
pub use mutex::Mutex;
#[cfg(feature = "raii-locks")]
pub use mutex::{CeilingMutex, InterruptMutex, MutexGuard};
#[cfg(all(feature = "multithreading", feature = "async"))]
pub use notify::AsyncWaitMarker;
pub use once::Once;
pub use once_lock::OnceLock;
pub use protected::Protected;
#[cfg(feature = "multithreading")]
pub use {
    channel::{CeilingChannel, Channel, SendUntilError, TryRecvError, TrySendError},
    notify::Notify,
    protected::{BarrierResult, TimedOut, WaitMarker},
    semaphore::Semaphore,
};

pub use ::portable_atomic as atomic;

pub use critical_section::{self, CriticalSection};

#[cfg(feature = "priority-inheritance")]
pub(crate) use lock::CoreInheritanceLock;
#[cfg(feature = "priority-inheritance")]
pub use lock::InheritanceLock;
pub use lock::{
    CeilingLock, InterruptLock, InterruptLockKey, LockOps, LockResult, NestingLock, PreemptLock,
    PreemptLockKey, RawCeilingLock, ScopedLock, SpinLock, TryLockError, TryLockResult, Unlock,
};
pub(crate) use lock::{CoreCeilingLock, CoreInterruptLock, CorePreemptLock, CorePreemptLockKey};
