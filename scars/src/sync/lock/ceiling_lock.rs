//! Immediate priority ceiling locks.
//!
//! A ceiling lock names a priority. Holding it raises the holder's
//! active priority to that ceiling on the holder's core: an interrupt
//! ceiling sets the core's interrupt threshold, which masks every
//! interrupt at or below it and the service call with them, so no
//! thread switch occurs; a thread ceiling holds the scheduler off every
//! thread at or below it. A context whose active priority is above the
//! ceiling may not acquire the lock, so on one core at most one context
//! holds it at a time and the holder is never displaced by another
//! candidate. Nothing blocks: contention is excluded by the protocol,
//! and a violation of the protocol is a fault.
//!
//! An interrupt ceiling therefore admits threads and interrupt handlers
//! alike: a thread inside the section runs with the ceiling's
//! interrupts masked, and a handler at or below the ceiling inside it
//! excludes the threads and the other handlers the same way. Data
//! behind such a lock is shared between the two kinds of context
//! without a wait on either side, which no blocking mutex offers a
//! handler.
//!
//! A ceiling lock has no wait list. The scheduler and the interrupt
//! threshold run a context only while its priority is above every
//! ceiling that another context of its core holds, so no other context
//! holds a ceiling lock it requests, and taking one never waits. No
//! context waits for a ceiling lock while holding another: ceiling locks
//! do not deadlock. A thread holding a ceiling lock of either kind does
//! not block: its delays, waits and yields, and every other call that
//! may block, raise `BlockedUnderLock` on entry, so no section includes
//! time blocked.
//!
//! Two forms enter a ceiling:
//!
//! - The closure-scoped section, [`CeilingLock::with`], needs no
//!   instance. It raises the calling core's threshold and the caller's
//!   nesting ceiling for the closure. On return it restores the
//!   nesting ceiling and sets the threshold to the ceilings the caller
//!   still holds, over the masking it was dispatched at; sections nest,
//!   in non-decreasing ceiling order. Its key opens cells keyed by the
//!   lock type.
//! - The scoped guard, [`CeilingLock::lock`], acts on a
//!   [`RawCeilingLock`] instance: it records the holder in
//!   `owner` and links the lock into the holder's lock list, ordered by
//!   ceiling, so guards drop in any order and the holder's active
//!   priority is the list head. The guard is `!Send`. Available with
//!   `raii-locks`.
//!
//! The lock is per-core. [`CeilingLock<CEILING, CORE>`] checks the
//! core once at entry through a [`CoreToken<CORE>`]. See the
//! [`lock`](super) module for the rule.
//!
//! Errors, each a `RuntimeError`: `CeilingBelowPriority` for a
//! caller above the ceiling, `IdleThreadCeilingLock` from the idle
//! thread, `CeilingLockUnderInheritance` from a thread holding an inheritance
//! lock, `LockAlreadyHeld` for a holder acquiring again,
//! `LockNotOwned` for a release by another context,
//! `LockHeldAtHandlerReturn` for an interrupt or event handler returning
//! with a scoped guard held, and `WrongCore`. A scoped acquisition and
//! release are O(n) in the locks the holder already holds, for the
//! ordered list insertion.
//!
//! A section keying a cell shared by an interrupt handler and a thread:
//!
//! ```rust,ignore
//! const CEILING: Priority = Priority::interrupt(2);
//! static SAMPLES: LockedCell<u32, CeilingLock<CEILING>> = LockedCell::new(0);
//!
//! type TickF = impl InterruptHandlerFn;
//! type ReaderF = impl ThreadFn;
//! static TICK: InterruptHandler<{ Priority::interrupt(2) }, TickF> = InterruptHandler::new();
//! static READER: Thread<{ Priority::thread(1) }, ReaderF> = Thread::new("reader");
//!
//! #[scars::init]
//! #[define_opaque(TickF, ReaderF)]
//! fn init() {
//!     // At the ceiling: the section excludes the reader's section.
//!     TICK.init(Interrupt::TIM3 as u16)
//!         .attach(|| CeilingLock::<CEILING>::with(|key| SAMPLES.set(key, SAMPLES.get(key) + 1)))
//!         .enable();
//!
//!     // Below the ceiling: the section masks the handler until the
//!     // closure returns.
//!     READER
//!         .init(STACK.init())
//!         .attach(|| loop {
//!             let taken = CeilingLock::<CEILING>::with(|key| SAMPLES.replace(key, 0));
//!             report(taken);
//!             scars::delay(Duration::from_secs(1));
//!         })
//!         .start();
//! }
//! ```
//!
//! A guard, held across statements and dropped in any order:
//!
//! ```rust,ignore
//! static BUS: CeilingLock<CEILING> = CeilingLock::new();
//!
//! let guard = Pin::static_ref(&BUS).lock();
//! spi.transfer(&mut frame);
//! drop(guard);
//! ```
//!
//! A `CeilingMutex<T, CEILING>` pairs the guard form with the data it
//! protects.

use super::{CorePreemptLock, NestingLock, TryLockError};
#[cfg(feature = "raii-locks")]
use super::{LockOps, ScopedLock, TryLockResult, Unlock};
#[cfg(feature = "raii-locks")]
use crate::fault::{KernelPanic, kernel_panic};
#[cfg(feature = "raii-locks")]
use crate::interrupt::RawInterruptHandler;
use crate::kernel::hal::{CoreId, CoreToken};
#[cfg(feature = "raii-locks")]
use crate::kernel::list::{Node, impl_linked};
#[cfg(feature = "track-locks")]
use crate::kernel::lock_tracking::{self, LockKind};
use crate::kernel::{
    Priority,
    scheduler::{ExecutionContext, Scheduler},
};
use crate::priority::PriorityOpt;
use crate::runtime_error;
#[cfg(feature = "raii-locks")]
use crate::sync::atomic::{AtomicPtr, Ordering};
#[cfg(feature = "raii-locks")]
use crate::thread::{LockListTag, RawThread};
#[cfg(all(feature = "raii-locks", feature = "track-locks"))]
use core::cell::Cell;
use core::marker::PhantomData;
#[cfg(feature = "raii-locks")]
use core::ops::Deref;
#[cfg(all(feature = "raii-locks", feature = "track-locks"))]
use core::panic::Location;
#[cfg(feature = "raii-locks")]
use core::pin::Pin;

/// Immediate priority ceiling lock, bound to one core.
///
/// Holding the lock raises the holder's active priority to
/// `ceiling_priority`: for an interrupt ceiling the core's interrupt
/// threshold masks every interrupt at or below it, and the service call
/// with them, so no thread switch occurs; for a thread ceiling the
/// scheduler runs no thread at or below it. A context whose active
/// priority is above the ceiling may not acquire the lock
/// (`CeilingBelowPriority`), so at most one context on the core
/// ever holds it, and the holder is never preempted by another
/// candidate. The holder releases it; the idle thread may not acquire
/// it, and a thread holding an inheritance lock may not either.
///
/// The scoped-guard form (`lock`) acts on an instance: it records the
/// owner and links the lock into the owner's lock list, so that guards
/// drop in any order. The closure-scoped form (`with`) uses the
/// associated functions alone: it raises the ceiling for the closure
/// and restores the previous one on return, with no instance and no
/// owner.
pub struct RawCeilingLock {
    pub ceiling_priority: Priority,

    /// The core the lock excludes on. Every acquisition runs on it.
    pub core: CoreId,

    /// The holding thread or interrupt handler; null while free. Set by
    /// the acquirer's compare-exchange from null and cleared by the
    /// holder's compare-exchange back to null, both on `core`.
    #[cfg(feature = "raii-locks")]
    pub(crate) owner: AtomicPtr<()>,

    /// Link in the holder's lock list, ordered by ceiling; the list's
    /// head is the holder's active ceiling. Written under the holder's
    /// preempt lock (thread) or in the holder's own context (interrupt).
    #[cfg(feature = "raii-locks")]
    lock_list_node: Node<Self, LockListTag>,

    /// The call that took the lock, while a guard holds it. Written by
    /// the holder on `core` after its acquisition, and read by the fault
    /// path of `core`.
    #[cfg(all(feature = "raii-locks", feature = "track-locks"))]
    pub(crate) location: Cell<Option<&'static Location<'static>>>,
}

#[cfg(feature = "raii-locks")]
impl_linked!(lock_list_node, RawCeilingLock, LockListTag);

unsafe impl Send for RawCeilingLock {}
// SAFETY: every acquisition and release runs on `core`. `owner` is
// atomic. `lock_list_node` is written and read in the holder's own
// context or under the preempt lock of `core`, and read by the fault path
// of `core` with the core's interrupts masked. `location` is written by
// the holder alone and read by that fault path.
unsafe impl Sync for RawCeilingLock {}

impl RawCeilingLock {
    /// A lock at `ceiling_priority` on `core`. Panics for an interrupt
    /// priority above `MAX_INTERRUPT_PRIORITY`, which no threshold
    /// masks; in a constant, such as a static's initializer, that fails
    /// to compile.
    #[cfg(feature = "raii-locks")]
    pub const fn new(ceiling_priority: Priority, core: CoreId) -> RawCeilingLock {
        assert!(
            ceiling_priority.is_supported(),
            "Ceiling priority must be at most MAX_INTERRUPT_PRIORITY"
        );
        RawCeilingLock {
            ceiling_priority,
            core,
            owner: AtomicPtr::new(core::ptr::null_mut()),
            lock_list_node: Node::new(),
            #[cfg(feature = "track-locks")]
            location: Cell::new(None),
        }
    }

    /// # Safety
    /// `current_interrupt` is the executing handler, on `self.core`.
    #[cfg(feature = "raii-locks")]
    unsafe fn acquire_scoped_lock_in_interrupt(
        self: Pin<&Self>,
        current_interrupt: Pin<&'static RawInterruptHandler>,
    ) {
        if current_interrupt.priority() > self.ceiling_priority {
            runtime_error!(RuntimeError::CeilingBelowPriority);
        }

        // The threshold rises before the ownership write: from then on
        // no interrupt at or below the ceiling runs on this core, so the
        // only holder the compare-exchange can find is this handler.
        let ceiling_priority_opt = PriorityOpt::from(self.ceiling_priority);
        Scheduler::set_ceiling(ceiling_priority_opt);

        let current_interrupt_ptr = current_interrupt.as_ptr() as *const () as *mut ();
        // AcqRel pairs with the release's compare-exchange on `owner`:
        // the holder's lock-list update is visible before the lock reads
        // as free. The lock is core-bound, so program order carries the
        // same guarantee; the ordering states the pairing.
        match self.owner.compare_exchange(
            core::ptr::null_mut(),
            current_interrupt_ptr,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => {
                // SAFETY: `current_interrupt` is the executing handler
                // and now the holder; the lock is pinned for as long as
                // its list node is linked.
                unsafe {
                    current_interrupt.ceiling_lock_acquired(self);
                }
                // The acquisition leaves the handler's active priority
                // at the ceiling, which the threshold already is.
            }
            Err(current_owner) => {
                if current_owner == current_interrupt_ptr {
                    runtime_error!(RuntimeError::LockAlreadyHeld);
                } else {
                    kernel_panic(&KernelPanic::CeilingLockContended)
                }
            }
        }
    }

    /// # Safety
    /// `current_thread` is the executing thread, on `self.core`.
    #[cfg(feature = "raii-locks")]
    unsafe fn acquire_scoped_lock_in_thread(
        self: Pin<&Self>,
        current_thread: Pin<&'static RawThread>,
    ) {
        // Under the preempt lock against the scheduler's reads of the
        // thread's priority and lock list.
        CorePreemptLock::with(|pkey| {
            if Scheduler::is_idle_thread(&current_thread) {
                runtime_error!(RuntimeError::IdleThreadCeilingLock);
            }

            // The thread's active priority includes every ceiling it
            // holds, so a lock below a held ceiling is rejected here.
            if current_thread.priority(pkey) > self.ceiling_priority {
                runtime_error!(RuntimeError::CeilingBelowPriority);
            }

            // A later inheritance boost could lift the thread above the
            // ceiling, so the two protocols are not combined.
            #[cfg(feature = "priority-inheritance")]
            if current_thread.holds_inheritance_lock(pkey) {
                runtime_error!(RuntimeError::CeilingLockUnderInheritance);
            }

            // The ceiling rises before the ownership write. The preempt
            // lock excludes threads; an interrupt ceiling masks every
            // interrupt at or below it from here on, and a thread
            // ceiling leaves interrupts deliverable but faults any that
            // acquires, in its own ceiling check. So the only holder the
            // compare-exchange can find is this thread.
            let ceiling_priority_opt = PriorityOpt::from(self.ceiling_priority);
            Scheduler::set_ceiling(ceiling_priority_opt);

            let current_thread_ptr = current_thread.get_ref() as *const _ as *mut ();
            // AcqRel pairs with the release's compare-exchange on
            // `owner`, as in `acquire_scoped_lock_in_interrupt`.
            match self.owner.compare_exchange(
                core::ptr::null_mut(),
                current_thread_ptr,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    // SAFETY: `current_thread` is the executing thread
                    // and now the holder, `pkey` is its core's, and the
                    // lock is pinned for as long as its list node is
                    // linked.
                    unsafe {
                        current_thread.ceiling_lock_acquired(pkey, self);
                    }
                    // The acquisition leaves the thread's active priority
                    // at the ceiling, which the threshold already is.
                }
                Err(current_owner) => {
                    if current_owner == current_thread_ptr {
                        runtime_error!(RuntimeError::LockAlreadyHeld);
                    } else {
                        kernel_panic(&KernelPanic::CeilingLockContended)
                    }
                }
            }
        })
    }

    /// Acquire for the executing context, recording it as the holder.
    ///
    /// # Safety
    /// `CoreId::current() == self.core`.
    #[cfg(feature = "raii-locks")]
    unsafe fn acquire_scoped_lock(self: Pin<&Self>) {
        // SAFETY: the context is the executing one, on `self.core` by the
        // caller's guarantee.
        match Scheduler::current_execution_context() {
            ExecutionContext::Interrupt(current_interrupt) => unsafe {
                self.acquire_scoped_lock_in_interrupt(current_interrupt)
            },
            ExecutionContext::Thread(current_thread) => unsafe {
                self.acquire_scoped_lock_in_thread(current_thread)
            },
        }
    }

    /// Acquire and return the guard that releases on drop. The guard is
    /// `!Send`: the release runs on the acquiring core.
    ///
    /// # Safety
    /// `CoreId::current() == self.core`.
    #[cfg(feature = "raii-locks")]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub unsafe fn lock(self: Pin<&'static Self>) -> RawCeilingLockGuard {
        // SAFETY: the caller's guarantee.
        unsafe {
            self.acquire_scoped_lock();
        }
        RawCeilingLockGuard {
            lock: self,
            held: true,
            #[cfg(feature = "track-locks")]
            location: self.record_location(),
            _phantom: PhantomData,
        }
    }

    /// Record `Location::caller()` as the call that took the lock, which
    /// the calling context holds, and return it.
    #[cfg(all(feature = "raii-locks", feature = "track-locks"))]
    #[track_caller]
    fn record_location(&self) -> &'static Location<'static> {
        let location = Location::caller();
        self.location.set(Some(location));
        location
    }

    /// # Safety
    /// `current_interrupt` is the executing handler, on `self.core`.
    #[cfg(feature = "raii-locks")]
    unsafe fn release_scoped_lock_in_interrupt(
        self: Pin<&Self>,
        current_interrupt: Pin<&'static RawInterruptHandler>,
    ) {
        let current_interrupt_ptr = current_interrupt.as_ptr() as *const () as *mut ();
        // Relaxed suffices: `owner` is written on this core alone, and
        // the compare-exchange that clears it is the synchronizing
        // operation.
        let owner = self.owner.load(Ordering::Relaxed);

        // A free lock is left alone.
        if owner.is_null() {
            return;
        }

        // Faults here, before `ceiling_lock_released` reaches the
        // holder's lock list, whose membership assertion would fire.
        if owner != current_interrupt_ptr {
            runtime_error!(RuntimeError::LockNotOwned);
        }

        // The lock leaves the holder's list, and the holder's active
        // priority drops, before the lock reads as free.
        // SAFETY: `current_interrupt` is the holder, checked above, and
        // the lock is the pinned one its list links.
        unsafe {
            current_interrupt.ceiling_lock_released(self);
        }

        // AcqRel pairs with the acquire's compare-exchange on `owner`.
        // Succeeds: the holder was checked above and nothing else writes
        // `owner` on this core while the ceiling is held.
        self.owner
            .compare_exchange(
                current_interrupt_ptr,
                core::ptr::null_mut(),
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .unwrap_or_else(|_| runtime_error!(RuntimeError::LockNotOwned));

        // The handler's floor, raised to the ceilings it still holds, is
        // the threshold to leave in force.
        Scheduler::set_ceiling(current_interrupt.threshold());
    }

    /// # Safety
    /// `current_thread` is the executing thread, on `self.core`.
    #[cfg(feature = "raii-locks")]
    unsafe fn release_scoped_lock_in_thread(
        self: Pin<&Self>,
        current_thread: Pin<&'static RawThread>,
    ) {
        // Under the preempt lock against the scheduler's reads of the
        // thread's priority and lock list.
        CorePreemptLock::with(|pkey| {
            let current_thread_ptr = current_thread.get_ref() as *const _ as *mut ();
            // Relaxed suffices, as in `release_scoped_lock_in_interrupt`.
            let owner = self.owner.load(Ordering::Relaxed);

            // A free lock is left alone.
            if owner.is_null() {
                return;
            }

            // Faults here, before `ceiling_lock_released` reaches the
            // holder's lock list, whose membership assertion would fire.
            if owner != current_thread_ptr {
                runtime_error!(RuntimeError::LockNotOwned);
            }

            // The lock leaves the holder's list, and the holder's active
            // priority drops, before the lock reads as free.
            // SAFETY: `current_thread` is the holder, checked above,
            // `pkey` is its core's, and the lock is the pinned one its
            // list links.
            unsafe {
                current_thread.ceiling_lock_released(pkey, self);
            }

            // AcqRel pairs with the acquire's compare-exchange on
            // `owner`. Succeeds: the holder was checked above and nothing
            // else writes `owner` on this core while the ceiling is held.
            self.owner
                .compare_exchange(
                    current_thread_ptr,
                    core::ptr::null_mut(),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .unwrap_or_else(|_| runtime_error!(RuntimeError::LockNotOwned));

            // The thread's active priority, with this lock gone, is the
            // threshold to leave in force: a nesting section still open
            // or a lock still held keeps its ceiling.
            let new_priority = current_thread.priority(pkey);
            let new_ceiling_priority_opt = PriorityOpt::from(new_priority);
            Scheduler::set_ceiling(new_ceiling_priority_opt);

            // A thread the ceiling held back may now be the higher one.
            Scheduler::cond_reschedule(pkey);
        });
    }

    /// Release for the executing context. Raises `LockNotOwned`
    /// when another context holds the lock; a free lock is left alone.
    ///
    /// # Safety
    /// `CoreId::current() == self.core`.
    #[cfg(feature = "raii-locks")]
    unsafe fn release_scoped_lock(self: Pin<&Self>) {
        // SAFETY: the context is the executing one, on `self.core` by the
        // caller's guarantee.
        match Scheduler::current_execution_context() {
            ExecutionContext::Interrupt(current_interrupt) => unsafe {
                self.release_scoped_lock_in_interrupt(current_interrupt)
            },
            ExecutionContext::Thread(current_thread) => unsafe {
                self.release_scoped_lock_in_thread(current_thread)
            },
        }
    }

    /// Enter a ceiling section at `ceiling` on the calling core. Raises
    /// `CeilingBelowPriority` when the caller's active priority is
    /// above `ceiling`; the thread path raises `IdleThreadCeilingLock`
    /// from the idle thread and `CeilingLockUnderInheritance` from a thread
    /// holding an inheritance lock. The returned state goes to
    /// [`release_nesting_lock`](Self::release_nesting_lock).
    pub(crate) fn acquire_nesting_lock(ceiling: Priority) -> CeilingLockRestoreState {
        Self::try_acquire_nesting_lock(ceiling)
            .unwrap_or_else(|_| runtime_error!(RuntimeError::CeilingBelowPriority))
    }

    /// [`acquire_nesting_lock`](Self::acquire_nesting_lock), returning
    /// `Err(())` on a ceiling violation.
    pub(crate) fn try_acquire_nesting_lock(
        ceiling: Priority,
    ) -> Result<CeilingLockRestoreState, ()> {
        match Scheduler::current_execution_context() {
            ExecutionContext::Interrupt(current_interrupt) => {
                if current_interrupt.priority() > ceiling {
                    return Err(());
                }
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                let saved_priority = current_interrupt.raise_nesting_lock_priority(ceiling);
                Ok(CeilingLockRestoreState { saved_priority })
            }
            // Under the preempt lock against the scheduler's reads of the
            // thread's priority.
            ExecutionContext::Thread(current_thread) => CorePreemptLock::with(|pkey| {
                if Scheduler::is_idle_thread(&current_thread) {
                    runtime_error!(RuntimeError::IdleThreadCeilingLock);
                }
                if current_thread.priority(pkey) > ceiling {
                    return Err(());
                }
                // A later inheritance boost could lift the thread above
                // the ceiling, so the two protocols are not combined. A
                // fault, not `Err`: the caller would report the `Err` as
                // a ceiling violation.
                #[cfg(feature = "priority-inheritance")]
                if current_thread.holds_inheritance_lock(pkey) {
                    runtime_error!(RuntimeError::CeilingLockUnderInheritance);
                }
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                let saved_priority = current_thread.raise_nesting_lock_priority(pkey, ceiling);
                Ok(CeilingLockRestoreState { saved_priority })
            }),
        }
    }

    /// Leave the ceiling section `restore_state` was returned for. The
    /// threshold left in force covers the scoped locks held at the
    /// release, wherever they were taken: a thread's is the ceiling it
    /// holds, a handler's its floor raised to the ceilings it holds.
    ///
    /// # Safety
    /// `restore_state` is from the innermost open section on the calling
    /// context: sections release in reverse order of entry. A state
    /// released out of order lowers the ceiling under a section still
    /// open, which exposes the data that section protects.
    pub(crate) unsafe fn release_nesting_lock(restore_state: CeilingLockRestoreState) {
        match Scheduler::current_execution_context() {
            ExecutionContext::Interrupt(current_interrupt) => {
                current_interrupt.set_nesting_lock_priority(restore_state.saved_priority);
                Scheduler::set_ceiling(current_interrupt.threshold());
            }
            ExecutionContext::Thread(current_thread) => {
                // Under the preempt lock against the scheduler's reads of
                // the thread's priority, which the restore lowers.
                CorePreemptLock::with(|pkey| {
                    current_thread.set_nesting_lock_priority(pkey, restore_state.saved_priority);
                    Scheduler::set_ceiling(current_thread.held_ceiling(pkey));
                    Scheduler::cond_reschedule(pkey);
                });

                // A thread leaving a wait-list closure clears the
                // `PinProtected` in-use guard that may have deferred a
                // kernel wake; retry it. Only the thread path can have
                // blocked the drain — the service call cannot preempt
                // an interrupt-context holder.
                Scheduler::retry_deferred_work();
            }
        }
    }

    /// [`try_acquire_nesting_lock`](Self::try_acquire_nesting_lock) for
    /// the kernel drain: the service-call handler, at interrupt
    /// priority, unlinking a timed-out or cancelled waiter from a wait
    /// list.
    ///
    /// A thread ceiling is below every interrupt, so the regular check
    /// rejects the drain as a caller above the ceiling. The drain acts
    /// for the waiting thread, not for itself. Its only competitor is a
    /// notifier thread on this core inside the same wait queue. The
    /// drain holds the preempt lock, which excludes that thread; a
    /// notifier preempted inside its closure is caught by the queue's
    /// `in_use` guard. A thread ceiling therefore admits the drain
    /// without the check and raises the ceiling as usual.
    ///
    /// An interrupt ceiling keeps the check: there a notifier may be an
    /// interrupt handler, which only the ceiling's mask excludes, and
    /// the drain, below the ceiling, acquires as any caller does.
    pub(crate) fn kernel_try_acquire_nesting_lock(
        ceiling: Priority,
    ) -> Result<CeilingLockRestoreState, ()> {
        if ceiling.is_interrupt() {
            return Self::try_acquire_nesting_lock(ceiling);
        }
        match Scheduler::current_execution_context() {
            ExecutionContext::Interrupt(current_interrupt) => {
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                let saved_priority = current_interrupt.raise_nesting_lock_priority(ceiling);
                Ok(CeilingLockRestoreState { saved_priority })
            }
            ExecutionContext::Thread(current_thread) => {
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                // Under the preempt lock against the scheduler's reads of
                // the thread's priority.
                let saved_priority = CorePreemptLock::with(|pkey| {
                    current_thread.raise_nesting_lock_priority(pkey, ceiling)
                });
                Ok(CeilingLockRestoreState { saved_priority })
            }
        }
    }
}

/// Guard of a scoped acquisition; releases on drop. `!Send` and
/// `!Sync`: the release runs on the acquiring core.
#[cfg(feature = "raii-locks")]
pub struct RawCeilingLockGuard {
    lock: Pin<&'static RawCeilingLock>,
    /// Whether this guard holds the lock. `Unlock::unlock` clears it, so
    /// a later `Drop` releases nothing; the guard's own context may hold
    /// the lock again through another guard by then.
    held: bool,
    /// The call that took the lock, which `relock` records again.
    #[cfg(feature = "track-locks")]
    location: &'static Location<'static>,
    _phantom: PhantomData<*const ()>,
}

#[cfg(feature = "raii-locks")]
impl Unlock for RawCeilingLockGuard {
    unsafe fn unlock(&mut self) {
        if self.held {
            self.held = false;
            // SAFETY: the guard is `!Send`, so it is on the core `lock`
            // was acquired on.
            unsafe { self.lock.release_scoped_lock() };
        }
    }

    fn relock(&mut self) {
        if self.held {
            runtime_error!(RuntimeError::LockAlreadyHeld);
        }
        // SAFETY: as in `unlock`.
        unsafe { self.lock.acquire_scoped_lock() };
        #[cfg(feature = "track-locks")]
        self.lock.location.set(Some(self.location));
        self.held = true;
    }
}

#[cfg(feature = "raii-locks")]
impl Deref for RawCeilingLockGuard {
    type Target = Pin<&'static RawCeilingLock>;

    fn deref(&self) -> &Self::Target {
        &self.lock
    }
}

#[cfg(feature = "raii-locks")]
impl Drop for RawCeilingLockGuard {
    fn drop(&mut self) {
        // SAFETY: `unlock` releases a held lock alone, on the acquiring
        // core: the guard is `!Send`.
        unsafe {
            self.unlock();
        }
    }
}

/// What a ceiling section restores on release. Not `Copy`: one release
/// per section.
pub struct CeilingLockRestoreState {
    /// The acquirer's nesting ceiling before the section; `None` outside
    /// any section.
    saved_priority: PriorityOpt,
}

/// Ceiling lock at `CEILING` on core `CORE`; see the
/// [module](self) for the protocol. [`with`](Self::with),
/// [`try_with`](Self::try_with) and [`lock`](Self::lock) check the
/// calling core against `CORE` once at entry, through a
/// [`CoreToken<CORE>`], and raise `WrongCore` on another core;
/// [`with_core`](Self::with_core) and
/// [`try_with_core`](Self::try_with_core) take that token.
#[repr(transparent)]
pub struct CeilingLock<const CEILING: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    /// The scoped-guard state; its `core` is `CORE`.
    raw: RawCeilingLock,
}

impl<const CEILING: Priority, const CORE: CoreId> CeilingLock<CEILING, CORE> {
    /// Fails compilation where evaluated for an unsupported `CEILING`.
    const CEILING_SUPPORTED: () = assert!(
        CEILING.is_supported(),
        "Ceiling priority must be at most MAX_INTERRUPT_PRIORITY"
    );

    #[cfg(feature = "raii-locks")]
    pub const fn new() -> Self {
        let () = Self::CEILING_SUPPORTED;
        Self {
            raw: RawCeilingLock::new(CEILING, CORE),
        }
    }

    /// `raw`, pinned with `self`.
    #[cfg(feature = "raii-locks")]
    fn raw(self: Pin<&Self>) -> Pin<&RawCeilingLock> {
        // SAFETY: structural pin projection; `raw` never moves out of the
        // pinned lock.
        unsafe { self.map_unchecked(|s| &s.raw) }
    }

    /// Acquire and return the guard. Raises `WrongCore` off `CORE`, and
    /// the errors of [`RawCeilingLock`]'s acquisition.
    ///
    /// The lock is `'static`: it is linked into its holder's lock list
    /// until the guard releases it, and a guard may be forgotten.
    #[cfg(feature = "raii-locks")]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn lock(self: Pin<&'static Self>) -> CeilingLockGuard<CEILING, CORE> {
        let _core = CoreToken::<CORE>::current();
        // SAFETY: the token proved `CoreId::current() == CORE`, and
        // `raw.core == CORE` by `new`.
        let raw = unsafe { self.raw().lock() };
        CeilingLockGuard { raw }
    }

    /// Release without a guard.
    ///
    /// # Safety
    /// `CoreId::current() == CORE`.
    #[cfg(feature = "raii-locks")]
    pub unsafe fn unlock(self: Pin<&Self>) {
        // SAFETY: `raw.core == CORE` by `new`, and the caller's guarantee
        // places the release on it.
        unsafe { self.raw().release_scoped_lock() };
    }

    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with<R>(f: impl FnOnce(CeilingLockKey<'_, CEILING, CORE>) -> R) -> R {
        Self::with_core(CoreToken::<CORE>::current(), f)
    }

    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_with<R>(
        f: impl FnOnce(CeilingLockKey<'_, CEILING, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        Self::try_with_core(CoreToken::<CORE>::current(), f)
    }

    /// Like [`with`](Self::with) but the caller passes in a
    /// [`CoreToken<CORE>`] they already hold instead of re-acquiring
    /// one. Saves the wrong-core check at the call site.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn with_core<R>(
        _core: CoreToken<'_, CORE>,
        f: impl FnOnce(CeilingLockKey<'_, CEILING, CORE>) -> R,
    ) -> R {
        let () = Self::CEILING_SUPPORTED;
        let restore_state = RawCeilingLock::acquire_nesting_lock(CEILING);
        #[cfg(feature = "track-locks")]
        let tracking = lock_tracking::track_section(LockKind::Nesting, PriorityOpt::some(CEILING));
        // SAFETY: the section is open on `CORE`, which the token proved.
        let key = unsafe { CeilingLockKey::new() };

        let result = f(key);

        #[cfg(feature = "track-locks")]
        lock_tracking::untrack(tracking);
        // SAFETY: the state of the section entered above; `f` returned,
        // so every section it opened is closed.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        result
    }

    /// Like [`try_with`](Self::try_with) but the caller passes in a
    /// [`CoreToken<CORE>`] they already hold.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_with_core<R>(
        _core: CoreToken<'_, CORE>,
        f: impl FnOnce(CeilingLockKey<'_, CEILING, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        let () = Self::CEILING_SUPPORTED;
        let restore_state = RawCeilingLock::try_acquire_nesting_lock(CEILING)
            .map_err(|_| TryLockError::WouldBlock)?;
        #[cfg(feature = "track-locks")]
        let tracking = lock_tracking::track_section(LockKind::Nesting, PriorityOpt::some(CEILING));
        // SAFETY: the section is open on `CORE`, which the token proved.
        let key = unsafe { CeilingLockKey::new() };
        let result = f(key);
        #[cfg(feature = "track-locks")]
        lock_tracking::untrack(tracking);
        // SAFETY: as in `with_core`.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        Ok(result)
    }
}

/// `CeilingLock::lock` does not lock a `CeilingLock` in a local.
///
/// ```compile_fail,E0597
/// #![no_std]
/// #![no_main]
///
/// use core::pin::pin;
/// use scars::Priority;
/// use scars::sync::CeilingLock;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let lock = pin!(<CeilingLock<{ Priority::thread(1) }>>::new());
///     let _guard = lock.as_ref().lock();
/// }
/// ```
#[cfg(all(doctest, feature = "raii-locks"))]
struct LockTakesStatic;

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority, const CORE: CoreId> Default for CeilingLock<CEILING, CORE> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "raii-locks")]
pub struct CeilingLockGuard<const CEILING: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    /// Releases the lock when dropped, on the acquiring core: the raw
    /// guard is `!Send`.
    raw: RawCeilingLockGuard,
}

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority, const CORE: CoreId> Unlock for CeilingLockGuard<CEILING, CORE> {
    unsafe fn unlock(&mut self) {
        // SAFETY: the raw guard's own contract.
        unsafe {
            self.raw.unlock();
        }
    }

    fn relock(&mut self) {
        self.raw.relock();
    }
}

impl<const CEILING: Priority, const CORE: CoreId> super::sealed::Sealed
    for CeilingLock<CEILING, CORE>
{
}

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority, const CORE: CoreId> LockOps for CeilingLock<CEILING, CORE> {
    type Guard = CeilingLockGuard<CEILING, CORE>;

    fn lock(&'static self) -> Self::Guard {
        Pin::static_ref(self).lock()
    }

    fn try_lock(&'static self) -> TryLockResult<Self::Guard> {
        Ok(self.lock())
    }
}

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority, const CORE: CoreId> ScopedLock for CeilingLock<CEILING, CORE> {
    const DEFAULT: Self = Self::new();
}

impl<const CEILING: Priority, const CORE: CoreId> NestingLock for CeilingLock<CEILING, CORE> {
    type Key<'guard> = CeilingLockKey<'guard, CEILING, CORE>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    fn kernel_try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        let restore_state = RawCeilingLock::kernel_try_acquire_nesting_lock(CEILING)
            .map_err(|_| TryLockError::WouldBlock)?;
        // SAFETY: the section is open on the calling core, which the
        // trait's `with` on this type checked is `CORE`.
        let key = unsafe { CeilingLockKey::new() };
        let result = f(key);
        // SAFETY: as in `with_core`.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        Ok(result)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        // SAFETY: the trait's contract: a section is open on `CORE`.
        unsafe { CeilingLockKey::new() }
    }
}

unsafe impl<const CEILING: Priority, const CORE: CoreId> Send for CeilingLock<CEILING, CORE> {}
unsafe impl<const CEILING: Priority, const CORE: CoreId> Sync for CeilingLock<CEILING, CORE> {}

#[derive(Clone, Copy, Debug)]
pub struct CeilingLockKey<'lock, const CEILING: Priority, const CORE: CoreId = { CoreId::DEFAULT }>
{
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'key, const CEILING: Priority, const CORE: CoreId> CeilingLockKey<'key, CEILING, CORE> {
    /// # Safety
    /// The caller must be inside a ceiling section at `CEILING` on
    /// `CORE`.
    #[inline(always)]
    pub unsafe fn new() -> Self {
        CeilingLockKey {
            _private: PhantomData,
        }
    }
}

#[cfg(all(test, feature = "khal-test", feature = "raii-locks"))]
mod tests {
    use super::*;
    use crate::interrupt::{InterruptHandler, InterruptHandlerFn, InterruptNumber};
    use crate::kernel::hal::get_interrupt_threshold;
    use crate::khal;
    use crate::sync::atomic::{AtomicU8, Ordering};

    const IRQ: InterruptNumber = 9;
    const HANDLER: Priority = Priority::interrupt(1);
    const CEILING: Priority = Priority::interrupt(2);

    static LOCK: CeilingLock<CEILING> = CeilingLock::new();

    /// The threshold, encoded as 0 for `None` and `t + 1` for `Some(t)`.
    fn encoded_threshold() -> u8 {
        get_interrupt_threshold().map_or(0, |t| t + 1)
    }

    fn decoded(threshold: &AtomicU8) -> Option<u8> {
        threshold.load(Ordering::SeqCst).checked_sub(1)
    }

    type CrossingF = impl InterruptHandlerFn;

    /// A handler leaves a ceiling section at the threshold of the
    /// ceilings it still holds over its own level: a scoped lock taken
    /// inside the section and held past it stays masked, and one
    /// released inside it leaves the handler's own level.
    #[test_case]
    #[define_opaque(CrossingF)]
    fn a_handler_leaves_a_section_at_the_ceilings_it_holds() {
        static HELD_PAST: AtomicU8 = AtomicU8::new(u8::MAX);
        static RELEASED_AFTER: AtomicU8 = AtomicU8::new(u8::MAX);
        static RELEASED_INSIDE: AtomicU8 = AtomicU8::new(u8::MAX);
        static HANDLER_CELL: InterruptHandler<HANDLER, CrossingF> = InterruptHandler::new();

        khal::reset();
        let handler = HANDLER_CELL.init(IRQ).attach(|| {
            let guard = CeilingLock::<CEILING>::with(|_| Pin::static_ref(&LOCK).lock());
            HELD_PAST.store(encoded_threshold(), Ordering::SeqCst);
            drop(guard);
            RELEASED_AFTER.store(encoded_threshold(), Ordering::SeqCst);

            let guard = Pin::static_ref(&LOCK).lock();
            CeilingLock::<CEILING>::with(move |_| drop(guard));
            RELEASED_INSIDE.store(encoded_threshold(), Ordering::SeqCst);
        });
        handler.enable();
        khal::pend_interrupt(IRQ);
        khal::pump();

        assert_eq!(decoded(&HELD_PAST), Some(2), "a lock held past the section");
        assert_eq!(decoded(&RELEASED_AFTER), Some(1), "the lock's release");
        assert_eq!(
            decoded(&RELEASED_INSIDE),
            Some(1),
            "a lock released inside the section"
        );
    }
}
