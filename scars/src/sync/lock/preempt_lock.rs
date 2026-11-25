use super::{NestingLock, TryLockError};
use crate::kernel::hal::{
    CoreId, CoreToken, NUM_CORES, acquire_local_lock, pend_service_call, release_local_lock,
};
#[cfg(feature = "track-locks")]
use crate::kernel::lock_tracking::{self, LockKind};
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
#[cfg(feature = "track-locks")]
use crate::priority::PriorityOpt;
use crate::sync::atomic::{AtomicPtr, Ordering};
use core::marker::PhantomData;

/// CORE-erased preempt-lock proof token. Carries the originating core
/// id as a runtime field; the type system makes no static claim about
/// which core holds the lock. [`CorePreemptLock::with`] and
/// [`CorePreemptLock::try_with`] mint it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CorePreemptLockKey<'lock> {
    pub core: CoreId,
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'lock> CorePreemptLockKey<'lock> {
    /// SAFETY: caller must hold the preempt lock on `core`.
    #[inline(always)]
    pub unsafe fn new(core: CoreId) -> Self {
        CorePreemptLockKey {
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

/// CORE-erased preempt-lock primitive. The preempt-lock state lives in
/// the per-core `PREEMPT_LOCK` static array.
/// [`CorePreemptLock::with`] / [`CorePreemptLock::try_with`] acquire the
/// calling core's preempt lock and yield a [`CorePreemptLockKey`] with
/// `core = CoreId::current()`. Acquisitions nest and release in reverse
/// order.
///
/// `!Send` and `!Sync`, and every cell keyed by it is `!Sync`: the
/// object holding such a cell is shared through its own `unsafe impl`,
/// which states how a key reaches the cell only on the object's core.
pub(crate) struct CorePreemptLock {
    _not_send_sync: PhantomData<*const ()>,
}

impl CorePreemptLock {
    #[inline(always)]
    pub fn with<R>(f: impl FnOnce(CorePreemptLockKey<'_>) -> R) -> R {
        let restore_state = unsafe { acquire_nesting_lock_inner() };
        let key = unsafe { CorePreemptLockKey::new(CoreId::current()) };
        let result = f(key);
        unsafe { release_nesting_lock_inner(restore_state) };
        result
    }

    #[inline(always)]
    pub fn try_with<R>(f: impl FnOnce(CorePreemptLockKey<'_>) -> R) -> Result<R, TryLockError> {
        match unsafe { try_acquire_nesting_lock_inner() } {
            Ok(restore_state) => {
                let key = unsafe { CorePreemptLockKey::new(CoreId::current()) };
                let result = f(key);
                unsafe { release_nesting_lock_inner(restore_state) };
                Ok(result)
            }
            Err(err) => Err(err),
        }
    }
}

static PREEMPT_LOCK: [AtomicPtr<()>; NUM_CORES] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; NUM_CORES];

mod sealed {
    use super::CoreId;

    /// Saved preempt-lock state captured at acquire and consumed at
    /// release. Records the previous owner pointer (used to detect
    /// whether this is the outermost acquire) and the originating
    /// core (so release can index `PREEMPT_LOCK[core]` without
    /// re-reading `CoreId::current()` and can `debug_assert!` that
    /// release runs on the same core as acquire).
    pub enum PreemptLockRestoreState {
        Interrupt { prev: *const (), core: CoreId },
        Thread { prev: *const (), core: CoreId },
    }

    impl PreemptLockRestoreState {
        pub fn is_null(&self) -> bool {
            match self {
                PreemptLockRestoreState::Interrupt { prev, .. } => prev.is_null(),
                PreemptLockRestoreState::Thread { prev, .. } => prev.is_null(),
            }
        }

        pub fn core(&self) -> CoreId {
            match self {
                PreemptLockRestoreState::Interrupt { core, .. } => *core,
                PreemptLockRestoreState::Thread { core, .. } => *core,
            }
        }
    }
}

impl super::sealed::Sealed for CorePreemptLock {}

impl NestingLock for CorePreemptLock {
    type Key<'a> = CorePreemptLockKey<'a>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        unsafe { CorePreemptLockKey::new(CoreId::current()) }
    }
}

pub type PreemptLockRestoreState = sealed::PreemptLockRestoreState;

#[inline]
pub fn is_preempt_allowed() -> bool {
    let core = CoreId::current().as_usize();
    PREEMPT_LOCK[core].load(Ordering::SeqCst).is_null()
}

#[derive(Clone, Copy, Debug)]
pub struct PreemptLockKey<'lock, const CORE: CoreId = { CoreId::DEFAULT }> {
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'lock, const CORE: CoreId> PreemptLockKey<'lock, CORE> {
    /// Creates a pre-emption lock token.
    #[inline(always)]
    pub unsafe fn new() -> Self {
        PreemptLockKey {
            _private: PhantomData,
        }
    }

    /// A held preempt-lock proves the holder is executing on core `CORE`.
    /// Downgrade it to a [`CoreToken`] for nested operations that only need
    /// the core-affinity proof, not the lock itself.
    #[inline(always)]
    pub fn as_core_token(&self) -> &CoreToken<'lock, CORE> {
        // SAFETY: both are zero-sized phantom types with identical layout
        // (PhantomData<*const &'k ()>-style) and the same `'lock` / `CORE`
        // parameterisation.
        unsafe { &*(self as *const Self as *const CoreToken<'lock, CORE>) }
    }
}

/// Preempt lock of core `CORE`: holds off thread switches on that core
/// and leaves its interrupts enabled. [`with`](Self::with) /
/// [`try_with`](Self::try_with) check the calling core against `CORE`
/// through a [`CoreToken<CORE>`], raise `WrongCore` on another core, and
/// acquire the calling core's preempt lock;
/// [`with_core`](Self::with_core) and
/// [`try_with_core`](Self::try_with_core) take that token. Acquisitions
/// nest and release in reverse order.
pub struct PreemptLock<const CORE: CoreId = { CoreId::DEFAULT }>;

impl<const CORE: CoreId> PreemptLock<CORE> {
    pub const fn new() -> Self {
        Self
    }

    /// Enter a preempt-locked section, asserting the calling core matches
    /// `CORE` once at the wrong-core check (via [`CoreToken::current`]).
    /// User-facing entry point.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with<R>(f: impl FnOnce(PreemptLockKey<'_, CORE>) -> R) -> R {
        let core = CoreToken::<CORE>::current();
        Self::with_core(&core, f)
    }

    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_with<R>(f: impl FnOnce(PreemptLockKey<'_, CORE>) -> R) -> Result<R, TryLockError> {
        let core = CoreToken::<CORE>::current();
        Self::try_with_core(&core, f)
    }

    /// Enter a preempt-locked section using a previously-acquired
    /// [`CoreToken`] as proof of core affinity. Skips the wrong-core check
    /// — the key already proved we're on `CORE`.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with_core<'k, R>(
        _core: &'k CoreToken<'_, CORE>,
        f: impl FnOnce(PreemptLockKey<'k, CORE>) -> R,
    ) -> R {
        let restore_state = unsafe { acquire_nesting_lock_inner() };
        #[cfg(feature = "track-locks")]
        let tracking = lock_tracking::track_section(LockKind::Preempt, PriorityOpt::none());
        let key = unsafe { PreemptLockKey::new() };
        let result = f(key);
        #[cfg(feature = "track-locks")]
        lock_tracking::untrack(tracking);
        unsafe { release_nesting_lock_inner(restore_state) };
        result
    }

    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_with_core<'k, R>(
        _core: &'k CoreToken<'_, CORE>,
        f: impl FnOnce(PreemptLockKey<'k, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        match unsafe { try_acquire_nesting_lock_inner() } {
            Ok(restore_state) => {
                #[cfg(feature = "track-locks")]
                let tracking = lock_tracking::track_section(LockKind::Preempt, PriorityOpt::none());
                let key = unsafe { PreemptLockKey::new() };
                let result = f(key);
                #[cfg(feature = "track-locks")]
                lock_tracking::untrack(tracking);
                unsafe { release_nesting_lock_inner(restore_state) };
                Ok(result)
            }
            Err(err) => Err(err),
        }
    }
}

impl<const CORE: CoreId> super::sealed::Sealed for PreemptLock<CORE> {}

impl<const CORE: CoreId> NestingLock for PreemptLock<CORE> {
    type Key<'a> = PreemptLockKey<'a, CORE>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        unsafe { PreemptLockKey::new() }
    }
}

// Non-generic free functions holding the actual preempt-lock logic.
// `PreemptLock<CORE>::with_core` delegates here, so the kernel pays exactly
// one copy of this code regardless of NUM_CORES.

unsafe fn acquire_nesting_lock_inner() -> PreemptLockRestoreState {
    match Scheduler::current_execution_context() {
        ExecutionContext::Interrupt(_current_interrupt) => {
            crate::runtime_error!(RuntimeError::NotInThread)
        }
        ExecutionContext::Thread(current_thread) => {
            let core = CoreId::current();
            let previous_state = PREEMPT_LOCK[core.as_usize()].swap(
                current_thread.get_ref() as *const _ as *mut (),
                Ordering::Acquire,
            );
            PreemptLockRestoreState::Thread {
                prev: previous_state as *const _,
                core,
            }
        }
    }
}

unsafe fn try_acquire_nesting_lock_inner() -> Result<PreemptLockRestoreState, TryLockError> {
    match Scheduler::current_execution_context() {
        ExecutionContext::Interrupt(current_interrupt) => {
            let core = CoreId::current();
            // To acquire in interrupt, the lock may not be held by a thread or a
            // lower priority interrupt.
            match PREEMPT_LOCK[core.as_usize()].compare_exchange(
                core::ptr::null_mut(),
                current_interrupt.get_ref() as *const _ as *mut (),
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(previous_state) => {
                    // First lock in current interrupt handler
                    Ok(PreemptLockRestoreState::Interrupt {
                        prev: previous_state as *const _,
                        core,
                    })
                }
                Err(previous_state) => {
                    if previous_state == current_interrupt.get_ref() as *const _ as *mut () {
                        // Previous state was not null, but it points to the current interrupt context,
                        // therefore the lock was taken earlier in the current interrupt handler.
                        Ok(PreemptLockRestoreState::Interrupt {
                            prev: previous_state as *const _,
                            core,
                        })
                    } else {
                        // Lock not acquired. Thread or lower priority interrupt is holding the lock.
                        Err(TryLockError::WouldBlock)
                    }
                }
            }
        }
        ExecutionContext::Thread(current_thread) => {
            let core = CoreId::current();
            let previous_state = PREEMPT_LOCK[core.as_usize()].swap(
                current_thread.get_ref() as *const _ as *mut (),
                Ordering::Acquire,
            );
            Ok(PreemptLockRestoreState::Thread {
                prev: previous_state as *const _,
                core,
            })
        }
    }
}

unsafe fn release_nesting_lock_inner(restore_state: PreemptLockRestoreState) {
    if restore_state.is_null() {
        let core_id = restore_state.core();
        debug_assert_eq!(
            CoreId::current(),
            core_id,
            "preempt-lock released on different core than acquired"
        );
        let core = core_id.as_usize();

        // Release the preempt lock and hand off any work queued behind
        // it to the service call (PendSV). Producers conditional-pend
        // PendSV behind `is_preempt_allowed()`; while we held the lock
        // they skipped the pend, so we compensate here for any
        // deferred work or reschedule they queued. IRQs are disabled
        // for the brief window to close the race where a producer
        // checks the lock state right as we flip it.
        //
        // On Cortex-M the service call (PendSV) waits for PRIMASK and
        // BASEPRI to clear; the sim defers it while its critical
        // section or threshold masks it. Either way the actual
        // event-drain / context-switch happens at a safe point after
        // we return from here.
        // SAFETY: paired with the release below, on this core.
        unsafe { acquire_local_lock() };
        let any_pending =
            Scheduler::is_reschedule_pending() || Scheduler::is_deferred_work_pending();
        PREEMPT_LOCK[core].store(core::ptr::null_mut(), Ordering::Release);
        if any_pending {
            pend_service_call();
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { release_local_lock() };
    }
}
