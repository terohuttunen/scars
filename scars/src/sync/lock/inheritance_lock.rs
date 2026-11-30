use super::{CorePreemptLock, LockOps, ScopedLock, TryLockError, TryLockResult, Unlock};
use crate::kernel::hal::{self, CoreId, CoreToken};
use crate::kernel::{
    list::{Node, impl_linked},
    scheduler::{ExecutionContext, Scheduler},
};
use crate::runtime_error;
use crate::sync::Notify;
use crate::sync::atomic::{AtomicPtr, Ordering};
use crate::thread::{InheritanceLockListTag, RawThread};
#[cfg(feature = "track-locks")]
use core::cell::Cell;
use core::marker::PhantomData;
#[cfg(feature = "track-locks")]
use core::panic::Location;
use core::pin::Pin;
use pin_project::pin_project;

/// CORE-erased priority-inheritance lock: the core affinity is stored
/// at runtime. See [`InheritanceLock`] for the protocol.
#[pin_project]
pub(crate) struct CoreInheritanceLock {
    // The current owner of the lock
    owner: AtomicOwner,

    // Threads waiting for the lock
    #[pin]
    wait_queue: Notify<CorePreemptLock>,

    pub core: CoreId,

    // Node for thread lock list.
    // Only one thread owns the lock at any given time, and
    // the thread maintains a list of locks it holds.
    lock_list_node: Node<Self, InheritanceLockListTag>,

    /// The call that took the lock, while a guard holds it. Written by
    /// the holder on `core` after its acquisition, and read by the fault
    /// path of `core`.
    #[cfg(feature = "track-locks")]
    pub(crate) location: Cell<Option<&'static Location<'static>>>,
}

impl_linked!(lock_list_node, CoreInheritanceLock, InheritanceLockListTag);

impl CoreInheritanceLock {
    pub const fn new(core: CoreId) -> Self {
        Self {
            owner: AtomicOwner::new(),
            wait_queue: Notify::new(),
            core,
            lock_list_node: Node::new(),
            #[cfg(feature = "track-locks")]
            location: Cell::new(None),
        }
    }

    unsafe fn acquire_lock_unchecked(self: Pin<&Self>) {
        let ExecutionContext::Thread(current_thread) = Scheduler::current_execution_context()
        else {
            runtime_error!(RuntimeError::NotInThread)
        };
        // Read ahead of the attempts, which hold the preempt lock.
        let unmasked = Scheduler::is_block_unmasked();

        loop {
            let acquired = CorePreemptLock::with(|pkey| {
                // Ahead of the attempt: a waiter's boost of the idle thread
                // would queue a thread the scheduler never queues.
                if Scheduler::is_idle_thread(&current_thread) {
                    runtime_error!(RuntimeError::IdleThreadInheritanceLock);
                }
                // Ahead of the attempt: blocked on a held lock, a thread
                // holding a ceiling holds the scheduler off every thread at
                // or below it, the owner included.
                if current_thread.held_ceiling(pkey).is_some() {
                    runtime_error!(RuntimeError::InheritanceLockUnderCeiling);
                }
                // Ahead of the attempt: an acquisition may block, so the
                // preempt lock and masked interrupts fault whether the lock
                // is free or held.
                if !unmasked {
                    runtime_error!(RuntimeError::BlockedUnderLock);
                }
                match self.owner.take_ownership(current_thread) {
                    Ok(_) => {
                        unsafe {
                            current_thread.inheritance_lock_acquired(pkey, self);
                        }
                        true
                    }
                    Err(owner) => {
                        // The failed acquisition, the boost, and the
                        // wait arm share one preempt-locked section.
                        // `release_lock` runs entirely under the
                        // preempt lock, so the boost cannot land on a
                        // stale owner, and a release cannot slip in
                        // between the failed acquisition and the arm
                        // (which would lose the wakeup and leave this
                        // thread blocked on a free lock).
                        let current_priority = current_thread.priority(pkey);
                        owner.inherit_priority(pkey, current_priority);
                        self.project_ref().wait_queue.arm_current();
                        false
                    }
                }
            });
            if acquired {
                break;
            }
            // Commit the block outside the preempt lock so the drain
            // can run `block_current`; a notify that lands in between
            // is absorbed by the drain gate.
            Scheduler::set_pending_reschedule(
                crate::kernel::scheduler::RESCHEDULE_KIND_BLOCK_CURRENT,
            );
        }
    }

    unsafe fn try_acquire_lock_unchecked(self: Pin<&Self>) -> TryLockResult<()> {
        let ExecutionContext::Thread(current_thread) = Scheduler::current_execution_context()
        else {
            runtime_error!(RuntimeError::NotInThread)
        };

        // Ownership and the owner's lock list move together, as in
        // `acquire_lock_unchecked`, whose idle and ceiling checks this
        // repeats.
        CorePreemptLock::with(|pkey| {
            if Scheduler::is_idle_thread(&current_thread) {
                runtime_error!(RuntimeError::IdleThreadInheritanceLock);
            }
            if current_thread.held_ceiling(pkey).is_some() {
                runtime_error!(RuntimeError::InheritanceLockUnderCeiling);
            }
            match self.owner.take_ownership(current_thread) {
                Ok(_) => {
                    unsafe {
                        current_thread.inheritance_lock_acquired(pkey, self);
                    }
                    Ok(())
                }
                Err(_) => Err(TryLockError::WouldBlock),
            }
        })
    }

    fn release_lock(self: Pin<&Self>) {
        let ExecutionContext::Thread(current_thread) = Scheduler::current_execution_context()
        else {
            crate::runtime_error!(RuntimeError::NotInThread);
        };

        CorePreemptLock::with(|pkey| {
            // Validate ownership before touching the lock list.
            if !self.owner.owned_by_current(current_thread) {
                return;
            }

            unsafe { current_thread.inheritance_lock_released(pkey, self) };
            self.owner.release_ownership(current_thread);
            self.project_ref()
                .wait_queue
                .notify_one_pinned_with_key(pkey);
            // The release may have dropped this thread's effective
            // priority (inherited boost reset). Yield to any ready
            // thread that now outranks it; the woken waiter's resume
            // pends its own check.
            Scheduler::cond_reschedule(pkey);
        });
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn lock(self: Pin<&'static Self>) -> CoreInheritanceLockGuard {
        hal::check_core(self.core);
        unsafe { self.lock_unchecked() }
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_lock(self: Pin<&'static Self>) -> TryLockResult<CoreInheritanceLockGuard> {
        hal::check_core(self.core);
        unsafe { self.try_lock_unchecked() }
    }

    /// Acquire without the wrong-core check.
    ///
    /// # Safety
    ///
    /// Caller must ensure `CoreId::current() == self.core`. Use a
    /// CORE-typed wrapper ([`InheritanceLock<CORE>`]) that vends
    /// a [`CoreToken<CORE>`] for a safe entry point.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub unsafe fn lock_unchecked(self: Pin<&'static Self>) -> CoreInheritanceLockGuard {
        unsafe { self.acquire_lock_unchecked() };
        CoreInheritanceLockGuard {
            lock: self,
            held: true,
            #[cfg(feature = "track-locks")]
            location: self.record_location(),
            _phantom: PhantomData,
        }
    }

    /// Try-acquire without the wrong-core check.
    ///
    /// # Safety
    ///
    /// Caller must ensure `CoreId::current() == self.core`.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub unsafe fn try_lock_unchecked(
        self: Pin<&'static Self>,
    ) -> TryLockResult<CoreInheritanceLockGuard> {
        unsafe { self.try_acquire_lock_unchecked() }?;
        Ok(CoreInheritanceLockGuard {
            lock: self,
            held: true,
            #[cfg(feature = "track-locks")]
            location: self.record_location(),
            _phantom: PhantomData,
        })
    }

    /// Record `Location::caller()` as the call that took the lock, which
    /// the calling thread holds, and return it.
    #[cfg(feature = "track-locks")]
    #[track_caller]
    fn record_location(&self) -> &'static Location<'static> {
        let location = Location::caller();
        self.location.set(Some(location));
        location
    }
}

// SAFETY: every acquisition runs on `core`: `lock` and `try_lock` check
// it, the `_unchecked` forms take it as their precondition, and a guard
// is `!Send`, so its release runs there too. `wait_queue` is therefore
// reached under `core`'s preempt lock alone, `owner` is atomic,
// `lock_list_node` is linked into the holder's lock list under the
// holder's preempt lock, and `location` is written by the holder alone
// and read by the fault path of `core` with the core's interrupts masked.
unsafe impl Send for CoreInheritanceLock {}
unsafe impl Sync for CoreInheritanceLock {}

impl super::sealed::Sealed for CoreInheritanceLock {}

impl LockOps for CoreInheritanceLock {
    type Guard = CoreInheritanceLockGuard;

    fn lock(&'static self) -> Self::Guard {
        Pin::static_ref(self).lock()
    }

    fn try_lock(&'static self) -> TryLockResult<Self::Guard> {
        Pin::static_ref(self).try_lock()
    }
}

impl ScopedLock for CoreInheritanceLock {
    const DEFAULT: Self = Self::new(CoreId::DEFAULT);
}

pub(crate) struct CoreInheritanceLockGuard {
    lock: Pin<&'static CoreInheritanceLock>,
    /// Whether this guard holds the lock. `Unlock::unlock` clears it, so
    /// a later `Drop` releases nothing; another thread may hold the
    /// lock by then.
    held: bool,
    /// The call that took the lock, which `relock` records again.
    #[cfg(feature = "track-locks")]
    location: &'static Location<'static>,
    _phantom: PhantomData<*const ()>,
}

impl Drop for CoreInheritanceLockGuard {
    fn drop(&mut self) {
        if self.held {
            self.lock.release_lock();
        }
    }
}

impl Unlock for CoreInheritanceLockGuard {
    unsafe fn unlock(&mut self) {
        if self.held {
            self.held = false;
            self.lock.release_lock();
        }
    }

    fn relock(&mut self) {
        if self.held {
            runtime_error!(RuntimeError::LockAlreadyHeld);
        }
        // The guard is `!Send`, so this runs on the lock's core.
        unsafe { self.lock.acquire_lock_unchecked() };
        #[cfg(feature = "track-locks")]
        self.lock.location.set(Some(self.location));
        self.held = true;
    }
}

/// Lock of core `CORE` with single-hop priority inheritance, for
/// compatibility with code written without ceiling locks.
///
/// When a thread blocks on a contended lock, the lock owner's priority is
/// raised to the blocker's priority. The boost lasts until the owner
/// releases its last inheritance lock. Only the immediate owner is boosted;
/// chains of waiting threads are not walked transitively.
///
/// The lock is not deadlock free. It imposes no acquisition order:
/// threads whose lock orders form a cycle can deadlock, each blocked on
/// a lock the next holds. A consistent lock order excludes it.
///
/// [`lock`](Self::lock) / [`try_lock`](Self::try_lock) check the calling
/// core against `CORE` through a [`CoreToken<CORE>`] and raise
/// `WrongCore` on another core; [`lock_core`](Self::lock_core) and
/// [`try_lock_core`](Self::try_lock_core) take that token. Each raises
/// `IdleThreadInheritanceLock` from the idle thread, and so from `init`,
/// and `InheritanceLockUnderCeiling` for a thread holding a ceiling lock
/// or inside a ceiling section, whether the lock is free or held. `lock`
/// and `lock_core` also raise `BlockedUnderLock` for a thread holding the
/// preempt lock or running with interrupts disabled, whether the lock is
/// free or held.
///
/// The lock is `'static`: it is linked into its holder's lock list
/// until the guard releases it, and a guard may be forgotten.
#[repr(transparent)]
pub struct InheritanceLock<const CORE: CoreId = { CoreId::DEFAULT }> {
    inner: CoreInheritanceLock,
}

/// `InheritanceLock::lock` does not lock an `InheritanceLock` in a local.
///
/// ```compile_fail,E0597
/// #![no_std]
/// #![no_main]
///
/// use core::pin::pin;
/// use scars::sync::InheritanceLock;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let lock = pin!(<InheritanceLock>::new());
///     let _guard = lock.as_ref().lock();
/// }
/// ```
#[cfg(doctest)]
struct LockTakesStatic;

impl<const CORE: CoreId> InheritanceLock<CORE> {
    pub const fn new() -> Self {
        Self {
            inner: CoreInheritanceLock::new(CORE),
        }
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn lock(self: Pin<&'static Self>) -> InheritanceLockGuard<CORE> {
        self.lock_core(CoreToken::<CORE>::current())
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_lock(self: Pin<&'static Self>) -> TryLockResult<InheritanceLockGuard<CORE>> {
        self.try_lock_core(CoreToken::<CORE>::current())
    }

    /// Like [`lock`](Self::lock) but the caller passes in a
    /// [`CoreToken<CORE>`] they already hold instead of re-acquiring
    /// one. Saves the wrong-core check at the call site.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn lock_core(
        self: Pin<&'static Self>,
        _core: CoreToken<'_, CORE>,
    ) -> InheritanceLockGuard<CORE> {
        // SAFETY: `CoreToken::<CORE>` proves we're on CORE; the inner
        // lock's `core` is CORE by construction (`Self::new()` reflects
        // CORE into the inner).
        let inner = unsafe { self.map_unchecked(|s| &s.inner) };
        unsafe { inner.acquire_lock_unchecked() };
        InheritanceLockGuard {
            lock: inner,
            held: true,
            #[cfg(feature = "track-locks")]
            location: inner.record_location(),
            _phantom: PhantomData,
        }
    }

    /// Like [`try_lock`](Self::try_lock) but the caller passes in a
    /// [`CoreToken<CORE>`] they already hold.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_lock_core(
        self: Pin<&'static Self>,
        _core: CoreToken<'_, CORE>,
    ) -> TryLockResult<InheritanceLockGuard<CORE>> {
        let inner = unsafe { self.map_unchecked(|s| &s.inner) };
        unsafe { inner.try_acquire_lock_unchecked() }?;
        Ok(InheritanceLockGuard {
            lock: inner,
            held: true,
            #[cfg(feature = "track-locks")]
            location: inner.record_location(),
            _phantom: PhantomData,
        })
    }
}

unsafe impl<const CORE: CoreId> Send for InheritanceLock<CORE> {}
unsafe impl<const CORE: CoreId> Sync for InheritanceLock<CORE> {}

impl<const CORE: CoreId> super::sealed::Sealed for InheritanceLock<CORE> {}

impl<const CORE: CoreId> LockOps for InheritanceLock<CORE> {
    type Guard = InheritanceLockGuard<CORE>;

    fn lock(&'static self) -> Self::Guard {
        Pin::static_ref(self).lock()
    }

    fn try_lock(&'static self) -> TryLockResult<Self::Guard> {
        Pin::static_ref(self).try_lock()
    }
}

impl<const CORE: CoreId> ScopedLock for InheritanceLock<CORE> {
    const DEFAULT: Self = Self::new();
}

pub struct InheritanceLockGuard<const CORE: CoreId = { CoreId::DEFAULT }> {
    // Holds the inner `CoreInheritanceLock` directly so Drop delegates to
    // its `release_lock`; the const `CORE` parameter is a type-level
    // witness that the guard came from a CORE-typed entry point.
    lock: Pin<&'static CoreInheritanceLock>,
    /// As in [`CoreInheritanceLockGuard`].
    held: bool,
    /// As in [`CoreInheritanceLockGuard`].
    #[cfg(feature = "track-locks")]
    location: &'static Location<'static>,
    _phantom: PhantomData<*const ()>,
}

impl<const CORE: CoreId> Drop for InheritanceLockGuard<CORE> {
    fn drop(&mut self) {
        if self.held {
            self.lock.release_lock();
        }
    }
}

impl<const CORE: CoreId> Unlock for InheritanceLockGuard<CORE> {
    unsafe fn unlock(&mut self) {
        if self.held {
            self.held = false;
            self.lock.release_lock();
        }
    }

    fn relock(&mut self) {
        if self.held {
            runtime_error!(RuntimeError::LockAlreadyHeld);
        }
        // The guard is `!Send`, so this runs on CORE.
        unsafe { self.lock.acquire_lock_unchecked() };
        #[cfg(feature = "track-locks")]
        self.lock.location.set(Some(self.location));
        self.held = true;
    }
}

pub struct AtomicOwner {
    owner: AtomicPtr<RawThread>,
}

impl AtomicOwner {
    pub const fn new() -> Self {
        Self {
            owner: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    pub(crate) fn take_ownership(
        &self,
        current_thread: Pin<&'static RawThread>,
    ) -> Result<(), Pin<&'static RawThread>> {
        let current_thread = current_thread.get_ref() as *const _ as *mut _;
        self.owner
            .compare_exchange(
                core::ptr::null_mut(),
                current_thread,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .map(|_| ())
            .map_err(|owner| {
                if owner == current_thread {
                    crate::runtime_error!(RuntimeError::LockAlreadyHeld);
                }
                unsafe { Pin::new_unchecked(&*owner) }
            })
    }

    pub(crate) fn release_ownership(&self, current_thread: Pin<&'static RawThread>) {
        let current_thread = current_thread.get_ref() as *const _ as *mut _;
        if self.owner.load(Ordering::Relaxed) != current_thread {
            crate::runtime_error!(RuntimeError::LockNotOwned);
        }

        self.owner.store(core::ptr::null_mut(), Ordering::Release);
    }

    /// Whether `current_thread` holds the lock and may release it.
    /// `false` when the lock is free. Raises `LockNotOwned` when
    /// another thread holds it, ahead of `inheritance_lock_released`,
    /// whose lock-list membership assert would otherwise fire first.
    pub(crate) fn owned_by_current(&self, current_thread: Pin<&'static RawThread>) -> bool {
        let owner = self.owner.load(Ordering::Relaxed);
        if owner.is_null() {
            return false;
        }
        if owner != current_thread.get_ref() as *const _ as *mut _ {
            crate::runtime_error!(RuntimeError::LockNotOwned);
        }
        true
    }
}
