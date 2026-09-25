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
//! handler. A thread inside an interrupt-ceiling section does not
//! block: its delays, waits and yields raise `BlockingForbidden`.
//!
//! Two forms enter a ceiling:
//!
//! - The closure-scoped section, [`CeilingLock::with`] /
//!   [`CoreCeilingLock::with`], needs no instance. It raises the
//!   calling core's threshold and the caller's nesting ceiling for the
//!   closure and restores both on return; sections nest, in
//!   non-decreasing ceiling order. Its key opens cells keyed by the
//!   lock type.
//! - The scoped guard, [`CeilingLock::lock`] / [`CoreCeilingLock::lock`],
//!   acts on a [`RawCeilingLock`] instance: it records the holder in
//!   `owner` and links the lock into the holder's lock list, ordered by
//!   ceiling, so guards drop in any order and the holder's active
//!   priority is the list head. The guard is `!Send`. Available with
//!   `raii-locks`.
//!
//! The lock is per-core. [`CoreCeilingLock<CEILING, CORE>`] checks the
//! core once at entry through a [`CoreToken<CORE>`];
//! [`CeilingLock<CEILING>`] stores it at runtime, checks it on the
//! instance path, and hands out a key carrying the core on the section
//! path. See the [`lock`](super) module for the rule.
//!
//! Errors, each a `RuntimeError`: `CeilingPriorityViolation` for a
//! caller above the ceiling, `IdleThreadCeilingLock` from the idle
//! thread, `CeilingLockNotAllowed` from a thread holding an inheritance
//! lock, `RecursiveLock` for a holder acquiring again,
//! `LockOwnerViolation` for a release by another context, and
//! `WrongCore`. A scoped acquisition and release are O(n) in the locks
//! the holder already holds, for the ordered list insertion.
//!
//! A section keying a cell shared by an interrupt handler and a thread:
//!
//! ```rust,ignore
//! const CEILING: Priority = Priority::interrupt(2);
//! static SAMPLES: LockedCell<u32, CoreCeilingLock<CEILING>> = LockedCell::new(0);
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
//!     TICK.init(Interrupt::TIM2 as u16)
//!         .attach(|| CoreCeilingLock::<CEILING>::with(|key| SAMPLES.set(key, SAMPLES.get(key) + 1)))
//!         .enable();
//!
//!     // Below the ceiling: the section masks the handler until the
//!     // closure returns.
//!     READER
//!         .init(STACK.init())
//!         .attach(|| loop {
//!             let taken = CoreCeilingLock::<CEILING>::with(|key| SAMPLES.replace(key, 0));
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
//! static BUS: CoreCeilingLock<CEILING> = CoreCeilingLock::new();
//!
//! let guard = Pin::static_ref(&BUS).lock();
//! spi.transfer(&mut frame);
//! drop(guard);
//! ```
//!
//! A `CeilingMutex<T, CEILING>` pairs the guard form with the data it
//! protects.

#[cfg(feature = "raii-locks")]
use super::{LockOps, ScopedLock, TryLockResult, Unlock};
use super::{NestingLock, PreemptLock, TryLockError};
#[cfg(feature = "raii-locks")]
use crate::interrupt::RawInterruptHandler;
use crate::kernel::hal::{self, CoreId, CoreToken};
#[cfg(feature = "raii-locks")]
use crate::kernel::list::{Node, impl_linked};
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
use core::marker::PhantomData;
#[cfg(feature = "raii-locks")]
use core::ops::{Deref, DerefMut};
#[cfg(feature = "raii-locks")]
use core::pin::Pin;
use pin_project::pin_project;

/// Immediate priority ceiling lock, bound to one core.
///
/// Holding the lock raises the holder's active priority to
/// `ceiling_priority`: for an interrupt ceiling the core's interrupt
/// threshold masks every interrupt at or below it, and the service call
/// with them, so no thread switch occurs; for a thread ceiling the
/// scheduler runs no thread at or below it. A context whose active
/// priority is above the ceiling may not acquire the lock
/// (`CeilingPriorityViolation`), so at most one context on the core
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
}

#[cfg(feature = "raii-locks")]
impl_linked!(lock_list_node, RawCeilingLock, LockListTag);

unsafe impl Send for RawCeilingLock {}
unsafe impl Sync for RawCeilingLock {}

impl RawCeilingLock {
    #[cfg(feature = "raii-locks")]
    pub const fn new(ceiling_priority: Priority, core: CoreId) -> RawCeilingLock {
        RawCeilingLock {
            ceiling_priority,
            core,
            owner: AtomicPtr::new(core::ptr::null_mut()),
            lock_list_node: Node::new(),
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
            runtime_error!(RuntimeError::CeilingPriorityViolation);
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
                    runtime_error!(RuntimeError::RecursiveLock);
                } else {
                    panic!("Lock already owned. The scheduler should have prevented this.")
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
        PreemptLock::with(|pkey| {
            if Scheduler::is_idle_thread(&current_thread) {
                runtime_error!(RuntimeError::IdleThreadCeilingLock);
            }

            // The thread's active priority includes every ceiling it
            // holds, so a lock below a held ceiling is rejected here.
            if current_thread.priority(pkey) > self.ceiling_priority {
                runtime_error!(RuntimeError::CeilingPriorityViolation);
            }

            // A later inheritance boost could lift the thread above the
            // ceiling, so the two protocols are not combined.
            #[cfg(feature = "priority-inheritance")]
            if current_thread.holds_inheritance_lock(pkey) {
                runtime_error!(RuntimeError::CeilingLockNotAllowed);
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
                        runtime_error!(RuntimeError::RecursiveLock);
                    } else {
                        panic!("Lock already owned. The scheduler should have prevented this.")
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
    pub unsafe fn lock(self: Pin<&Self>) -> RawCeilingLockGuard<'_> {
        // SAFETY: the caller's guarantee.
        unsafe {
            self.acquire_scoped_lock();
        }
        RawCeilingLockGuard {
            lock: self,
            _phantom: PhantomData,
        }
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

        // A free lock is a guard unlocked and then dropped; the `Unlock`
        // contract admits it.
        if owner.is_null() {
            return;
        }

        // Faults here, before `ceiling_lock_released` reaches the
        // holder's lock list, whose membership assertion would fire.
        if owner != current_interrupt_ptr {
            runtime_error!(RuntimeError::LockOwnerViolation);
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
            .unwrap_or_else(|_| runtime_error!(RuntimeError::LockOwnerViolation));

        // The handler's active priority, with this lock gone, is the
        // threshold to leave in force.
        let new_priority = current_interrupt.priority();
        let new_ceiling_priority_opt = PriorityOpt::from(new_priority);
        Scheduler::set_ceiling(new_ceiling_priority_opt);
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
        PreemptLock::with(|pkey| {
            let current_thread_ptr = current_thread.get_ref() as *const _ as *mut ();
            // Relaxed suffices, as in `release_scoped_lock_in_interrupt`.
            let owner = self.owner.load(Ordering::Relaxed);

            // A free lock is a guard unlocked and then dropped; the
            // `Unlock` contract admits it.
            if owner.is_null() {
                return;
            }

            // Faults here, before `ceiling_lock_released` reaches the
            // holder's lock list, whose membership assertion would fire.
            if owner != current_thread_ptr {
                runtime_error!(RuntimeError::LockOwnerViolation);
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
                .unwrap_or_else(|_| runtime_error!(RuntimeError::LockOwnerViolation));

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

    /// Release for the executing context. Raises `LockOwnerViolation`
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
    /// `CeilingPriorityViolation` when the caller's active priority is
    /// above `ceiling`; the thread path raises `IdleThreadCeilingLock`
    /// from the idle thread and `CeilingLockNotAllowed` from a thread
    /// holding an inheritance lock. The returned state goes to
    /// [`release_nesting_lock`](Self::release_nesting_lock).
    pub(crate) fn acquire_nesting_lock(ceiling: Priority) -> CeilingLockRestoreState {
        Self::try_acquire_nesting_lock(ceiling)
            .unwrap_or_else(|_| runtime_error!(RuntimeError::CeilingPriorityViolation))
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
                let saved_ceiling = Scheduler::get_ceiling();
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                let saved_priority = current_interrupt.raise_nesting_lock_priority(ceiling);
                Ok(CeilingLockRestoreState {
                    saved_priority,
                    saved_ceiling,
                })
            }
            // Under the preempt lock against the scheduler's reads of the
            // thread's priority.
            ExecutionContext::Thread(current_thread) => PreemptLock::with(|pkey| {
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
                    runtime_error!(RuntimeError::CeilingLockNotAllowed);
                }
                let saved_ceiling = Scheduler::get_ceiling();
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                let saved_priority = current_thread.raise_nesting_lock_priority(ceiling);
                Ok(CeilingLockRestoreState {
                    saved_priority,
                    saved_ceiling,
                })
            }),
        }
    }

    /// Leave the ceiling section `restore_state` was returned for.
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
                Scheduler::set_ceiling(restore_state.saved_ceiling);
            }
            ExecutionContext::Thread(current_thread) => {
                current_thread.set_nesting_lock_priority(restore_state.saved_priority);

                PreemptLock::with(|pkey| {
                    Scheduler::set_ceiling(restore_state.saved_ceiling);
                    Scheduler::cond_reschedule(pkey);
                });

                // A thread leaving a wait-list closure clears the
                // `Protected` in-use guard that may have deferred a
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
    /// notifier thread on this core inside the same wait list. The
    /// drain holds the preempt lock, which excludes that thread; a
    /// notifier preempted inside its closure is caught by the list's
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
                let saved_ceiling = Scheduler::get_ceiling();
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                let saved_priority = current_interrupt.raise_nesting_lock_priority(ceiling);
                Ok(CeilingLockRestoreState {
                    saved_priority,
                    saved_ceiling,
                })
            }
            ExecutionContext::Thread(current_thread) => {
                let saved_ceiling = Scheduler::get_ceiling();
                let ceiling_priority_opt = PriorityOpt::from(ceiling);
                Scheduler::set_ceiling(ceiling_priority_opt);
                let saved_priority = current_thread.raise_nesting_lock_priority(ceiling);
                Ok(CeilingLockRestoreState {
                    saved_priority,
                    saved_ceiling,
                })
            }
        }
    }
}

/// Guard of a scoped acquisition; releases on drop. `!Send` and
/// `!Sync`: the release runs on the acquiring core.
#[cfg(feature = "raii-locks")]
pub struct RawCeilingLockGuard<'lock> {
    lock: Pin<&'lock RawCeilingLock>,
    _phantom: PhantomData<*const ()>,
}

#[cfg(feature = "raii-locks")]
impl<'lock> Unlock for RawCeilingLockGuard<'lock> {
    unsafe fn unlock(&mut self) {
        // SAFETY: the guard is `!Send`, so it is on the core `lock` was
        // acquired on.
        unsafe {
            self.lock.release_scoped_lock();
        }
    }

    fn relock(&mut self) {
        // SAFETY: as in `unlock`.
        unsafe { self.lock.acquire_scoped_lock() }
    }
}

#[cfg(feature = "raii-locks")]
impl<'lock> Deref for RawCeilingLockGuard<'lock> {
    type Target = Pin<&'lock RawCeilingLock>;

    fn deref(&self) -> &Self::Target {
        &self.lock
    }
}

#[cfg(feature = "raii-locks")]
impl<'lock> DerefMut for RawCeilingLockGuard<'lock> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.lock
    }
}

#[cfg(feature = "raii-locks")]
impl Drop for RawCeilingLockGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: a guard already unlocked finds the lock free, which
        // `release_scoped_lock` admits.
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
    /// The core's interrupt threshold before the section, which a
    /// scoped lock held across the section may have set below the
    /// acquirer's own priority.
    saved_ceiling: PriorityOpt,
}

/// CORE-erased ceiling lock primitive. `CEILING` is typed (the ceiling
/// priority is a compile-time constant), but the core affinity is
/// stored at runtime (`raw.core`).
///
/// Two complementary APIs:
///
/// - **Static**: [`CeilingLock::with`] / [`CeilingLock::try_with`]
///   take no instance; they raise the calling core's ceiling without
///   instance state, and exclude contexts on that core alone. The key
///   carries the core, for a cell shared between cores to check
///   against its own. The acquire-side check enforces the priority
///   ceiling protocol against the calling thread/interrupt priority.
///
/// - **Instance**: [`CeilingLock::lock`] / [`CeilingLock::try_lock`]
///   act on an owned `CeilingLock` instance; check
///   `CoreId::current() == self.raw.core` before acquiring; return a
///   [`CeilingLockGuard`] that releases on drop.
///
/// `CEILING` is a thread priority or an interrupt priority up to
/// `MAX_INTERRUPT_PRIORITY`; both APIs assert it at compile time.
#[pin_project]
pub struct CeilingLock<const CEILING: Priority> {
    #[pin]
    raw: RawCeilingLock,
}

impl<const CEILING: Priority> CeilingLock<CEILING> {
    /// Fails compilation where evaluated for an unsupported `CEILING`.
    const CEILING_SUPPORTED: () = assert!(
        CEILING.is_supported(),
        "Ceiling priority must be at most MAX_INTERRUPT_PRIORITY"
    );

    #[cfg(feature = "raii-locks")]
    pub const fn new(core: CoreId) -> Self {
        let () = Self::CEILING_SUPPORTED;
        Self {
            raw: RawCeilingLock::new(CEILING, core),
        }
    }

    /// Acquire and return the guard. Raises `WrongCore` off `raw.core`,
    /// and the errors of [`RawCeilingLock`]'s acquisition.
    #[cfg(feature = "raii-locks")]
    pub fn lock(self: Pin<&Self>) -> CeilingLockGuard<'_, CEILING> {
        hal::check_core(self.raw.core);
        // SAFETY: the core was checked.
        unsafe { self.lock_unchecked() }
    }

    /// Acquire without the wrong-core check.
    ///
    /// # Safety
    /// `CoreId::current() == self.raw.core`. [`CoreCeilingLock`] proves
    /// it through a [`CoreToken<CORE>`].
    #[cfg(feature = "raii-locks")]
    #[inline(always)]
    pub unsafe fn lock_unchecked(self: Pin<&Self>) -> CeilingLockGuard<'_, CEILING> {
        let this = self.project_ref();
        // SAFETY: the caller's guarantee.
        let raw_guard = unsafe { this.raw.lock() };
        CeilingLockGuard { raw: raw_guard }
    }

    /// Release without a guard.
    ///
    /// # Safety
    /// `CoreId::current() == self.raw.core`.
    #[cfg(feature = "raii-locks")]
    pub unsafe fn unlock(self: Pin<&Self>) {
        let this = self.project_ref();
        // SAFETY: the caller's guarantee.
        unsafe {
            this.raw.release_scoped_lock();
        }
    }

    /// Run `f` with the calling core's ceiling raised to `CEILING`.
    /// Raises `CeilingPriorityViolation` when the caller's active
    /// priority is above `CEILING`, `IdleThreadCeilingLock` from the
    /// idle thread, and `CeilingLockNotAllowed` from a thread holding an
    /// inheritance lock.
    #[inline(always)]
    pub fn with<R>(f: impl FnOnce(CeilingLockKey<'_, CEILING>) -> R) -> R {
        let () = Self::CEILING_SUPPORTED;
        let restore_state = RawCeilingLock::acquire_nesting_lock(CEILING);
        // SAFETY: the section is the calling core's.
        let key = unsafe { CeilingLockKey::new(CoreId::current()) };

        let result = f(key);

        // SAFETY: the state of the section entered above; `f` returned,
        // so every section it opened is closed.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        result
    }

    /// [`with`](Self::with), or `WouldBlock` on a ceiling violation.
    #[inline(always)]
    pub fn try_with<R>(
        f: impl FnOnce(CeilingLockKey<'_, CEILING>) -> R,
    ) -> Result<R, TryLockError> {
        let () = Self::CEILING_SUPPORTED;
        let restore_state = RawCeilingLock::try_acquire_nesting_lock(CEILING)
            .map_err(|_| TryLockError::WouldBlock)?;
        // SAFETY: the section is the calling core's.
        let key = unsafe { CeilingLockKey::new(CoreId::current()) };
        let result = f(key);
        // SAFETY: as in `with`.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        Ok(result)
    }

    /// [`with`](Self::with) on `core`; raises
    /// [`WrongCore`](crate::kernel::RuntimeError::WrongCore) if the calling
    /// core is another. Runtime-`CoreId` analog of
    /// [`CoreCeilingLock::<CEILING, CORE>::with_core`], which takes a
    /// [`CoreToken<CORE>`] witness.
    pub fn with_core<R>(core: CoreId, f: impl FnOnce(CeilingLockKey<'_, CEILING>) -> R) -> R {
        hal::check_core(core);
        Self::with(f)
    }

    /// [`try_with`](Self::try_with) on `core`; raises
    /// [`WrongCore`](crate::kernel::RuntimeError::WrongCore) if the calling
    /// core is another.
    pub fn try_with_core<R>(
        core: CoreId,
        f: impl FnOnce(CeilingLockKey<'_, CEILING>) -> R,
    ) -> Result<R, TryLockError> {
        hal::check_core(core);
        Self::try_with(f)
    }
}

#[cfg(feature = "raii-locks")]
pub struct CeilingLockGuard<'lock, const CEILING: Priority> {
    raw: RawCeilingLockGuard<'lock>,
}

#[cfg(feature = "raii-locks")]
impl<'lock, const CEILING: Priority> Unlock for CeilingLockGuard<'lock, CEILING> {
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

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority> LockOps for CeilingLock<CEILING> {
    type Guard<'guard> = CeilingLockGuard<'guard, CEILING>;

    fn lock(&self) -> Self::Guard<'_> {
        // SAFETY: the lock is linked into the owner's ceiling-lock list
        // only while held, and the returned guard carries this borrow
        // for exactly that long, so it cannot move while the list
        // points at it.
        let this = unsafe { Pin::new_unchecked(self) };
        this.lock()
    }

    fn try_lock(&self) -> TryLockResult<Self::Guard<'_>> {
        Ok(self.lock())
    }
}

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority> ScopedLock for CeilingLock<CEILING> {
    const DEFAULT: Self = Self::new(CoreId::DEFAULT);
}

impl<const CEILING: Priority> NestingLock for CeilingLock<CEILING> {
    type Key<'guard> = CeilingLockKey<'guard, CEILING>;

    fn with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> R {
        Self::with(f)
    }

    fn try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        Self::try_with(f)
    }

    fn kernel_try_with<R>(f: impl FnOnce(Self::Key<'_>) -> R) -> Result<R, TryLockError> {
        let restore_state = RawCeilingLock::kernel_try_acquire_nesting_lock(CEILING)
            .map_err(|_| TryLockError::WouldBlock)?;
        // SAFETY: the section is the calling core's.
        let key = unsafe { CeilingLockKey::new(CoreId::current()) };
        let result = f(key);
        // SAFETY: as in `CeilingLock::with`.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        Ok(result)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        // SAFETY: the trait's contract: a section is open on the calling
        // core.
        unsafe { CeilingLockKey::new(CoreId::current()) }
    }
}

unsafe impl<const CEILING: Priority> Send for CeilingLock<CEILING> {}
unsafe impl<const CEILING: Priority> Sync for CeilingLock<CEILING> {}

/// Proof of a ceiling section at `CEILING` on `core`. The section
/// excludes contexts on that core alone; an object bound to a core
/// checks `core` against its own with [`check_core`](Self::check_core).
#[derive(Clone, Copy, Debug)]
pub struct CeilingLockKey<'lock, const CEILING: Priority> {
    pub core: CoreId,
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'key, const CEILING: Priority> CeilingLockKey<'key, CEILING> {
    /// # Safety
    /// The caller must be inside a ceiling section at `CEILING` on
    /// `core`.
    #[inline(always)]
    pub unsafe fn new(core: CoreId) -> Self {
        CeilingLockKey {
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
            runtime_error!(RuntimeError::WrongCore);
        }
    }

    /// Re-type into a CORE-typed token; runtime check.
    #[inline(always)]
    pub fn lift<const CORE: CoreId>(self) -> CoreCeilingLockKey<'key, CEILING, CORE> {
        self.check_core(CORE);
        CoreCeilingLockKey {
            _private: PhantomData,
        }
    }
}

/// CORE-typed wrapper over [`CeilingLock<CEILING>`].
/// `CoreCeilingLock::<CEILING, CORE>::new()` constructs a
/// `CeilingLock::new(CORE)`; lock operations delegate to the inner.
/// The wrapper adds the static [`CoreToken<CORE>`] wrong-core check at
/// the API entry, so the inner's runtime core comparison is skipped
/// via `lock_unchecked`.
#[repr(transparent)]
pub struct CoreCeilingLock<const CEILING: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    inner: CeilingLock<CEILING>,
}

impl<const CEILING: Priority, const CORE: CoreId> CoreCeilingLock<CEILING, CORE> {
    #[cfg(feature = "raii-locks")]
    pub const fn new() -> Self {
        Self {
            inner: CeilingLock::new(CORE),
        }
    }

    /// Acquire and return the guard. Raises `WrongCore` off `CORE`, and
    /// the errors of [`RawCeilingLock`]'s acquisition.
    #[cfg(feature = "raii-locks")]
    pub fn lock(self: Pin<&Self>) -> CoreCeilingLockGuard<'_, CEILING, CORE> {
        let _core = CoreToken::<CORE>::current();
        // SAFETY: `inner` is pinned with `self`. The token proved
        // `CoreId::current() == CORE`, and `inner.raw.core == CORE` by
        // `new`.
        let inner = unsafe { self.map_unchecked(|s| &s.inner) };
        let inner_guard = unsafe { inner.lock_unchecked() };
        CoreCeilingLockGuard { inner: inner_guard }
    }

    /// Release without a guard.
    ///
    /// # Safety
    /// `CoreId::current() == CORE`.
    #[cfg(feature = "raii-locks")]
    pub unsafe fn unlock(self: Pin<&Self>) {
        // SAFETY: `inner` is pinned with `self`; the core is the
        // caller's guarantee.
        let inner = unsafe { self.map_unchecked(|s| &s.inner) };
        unsafe {
            inner.unlock();
        }
    }

    #[inline(always)]
    pub fn with<R>(f: impl FnOnce(CoreCeilingLockKey<'_, CEILING, CORE>) -> R) -> R {
        Self::with_core(CoreToken::<CORE>::current(), f)
    }

    #[inline(always)]
    pub fn try_with<R>(
        f: impl FnOnce(CoreCeilingLockKey<'_, CEILING, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        Self::try_with_core(CoreToken::<CORE>::current(), f)
    }

    /// Like [`with`](Self::with) but the caller passes in a
    /// [`CoreToken<CORE>`] they already hold instead of re-acquiring
    /// one. Saves the wrong-core check at the call site.
    #[inline(always)]
    pub fn with_core<R>(
        _core: CoreToken<'_, CORE>,
        f: impl FnOnce(CoreCeilingLockKey<'_, CEILING, CORE>) -> R,
    ) -> R {
        let () = CeilingLock::<CEILING>::CEILING_SUPPORTED;
        let restore_state = RawCeilingLock::acquire_nesting_lock(CEILING);
        // SAFETY: the section is open on `CORE`, which the token proved.
        let key = unsafe { CoreCeilingLockKey::new() };

        let result = f(key);

        // SAFETY: as in `CeilingLock::with`.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        result
    }

    /// Like [`try_with`](Self::try_with) but the caller passes in a
    /// [`CoreToken<CORE>`] they already hold.
    #[inline(always)]
    pub fn try_with_core<R>(
        _core: CoreToken<'_, CORE>,
        f: impl FnOnce(CoreCeilingLockKey<'_, CEILING, CORE>) -> R,
    ) -> Result<R, TryLockError> {
        let () = CeilingLock::<CEILING>::CEILING_SUPPORTED;
        let restore_state = RawCeilingLock::try_acquire_nesting_lock(CEILING)
            .map_err(|_| TryLockError::WouldBlock)?;
        // SAFETY: the section is open on `CORE`, which the token proved.
        let key = unsafe { CoreCeilingLockKey::new() };
        let result = f(key);
        // SAFETY: as in `CeilingLock::with`.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        Ok(result)
    }
}

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority, const CORE: CoreId> Default for CoreCeilingLock<CEILING, CORE> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "raii-locks")]
pub struct CoreCeilingLockGuard<
    'lock,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    // Holds the bare guard directly; Drop runs through it for the
    // actual release. The const `CORE` parameter is a type-level
    // witness that the guard came from a CORE-typed entry point.
    inner: CeilingLockGuard<'lock, CEILING>,
}

#[cfg(feature = "raii-locks")]
impl<'lock, const CEILING: Priority, const CORE: CoreId> Unlock
    for CoreCeilingLockGuard<'lock, CEILING, CORE>
{
    unsafe fn unlock(&mut self) {
        // SAFETY: the inner guard's own contract.
        unsafe {
            self.inner.unlock();
        }
    }

    fn relock(&mut self) {
        self.inner.relock();
    }
}

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority, const CORE: CoreId> LockOps for CoreCeilingLock<CEILING, CORE> {
    type Guard<'guard> = CoreCeilingLockGuard<'guard, CEILING, CORE>;

    fn lock(&self) -> Self::Guard<'_> {
        // SAFETY: as in `LockOps for CeilingLock`.
        let this = unsafe { Pin::new_unchecked(self) };
        this.lock()
    }

    fn try_lock(&self) -> TryLockResult<Self::Guard<'_>> {
        Ok(self.lock())
    }
}

#[cfg(feature = "raii-locks")]
impl<const CEILING: Priority, const CORE: CoreId> ScopedLock for CoreCeilingLock<CEILING, CORE> {
    const DEFAULT: Self = Self::new();
}

impl<const CEILING: Priority, const CORE: CoreId> NestingLock for CoreCeilingLock<CEILING, CORE> {
    type Key<'guard> = CoreCeilingLockKey<'guard, CEILING, CORE>;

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
        let key = unsafe { CoreCeilingLockKey::new() };
        let result = f(key);
        // SAFETY: as in `CeilingLock::with`.
        unsafe { RawCeilingLock::release_nesting_lock(restore_state) };
        Ok(result)
    }

    unsafe fn get_key_unchecked<'a>() -> Self::Key<'a> {
        // SAFETY: the trait's contract: a section is open on `CORE`.
        unsafe { CoreCeilingLockKey::new() }
    }
}

unsafe impl<const CEILING: Priority, const CORE: CoreId> Send for CoreCeilingLock<CEILING, CORE> {}
unsafe impl<const CEILING: Priority, const CORE: CoreId> Sync for CoreCeilingLock<CEILING, CORE> {}

#[derive(Clone, Copy, Debug)]
pub struct CoreCeilingLockKey<
    'lock,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    /// `!Send` and `!Sync`: a key proves a fact about the calling
    /// context alone.
    _private: PhantomData<*const &'lock ()>,
}

impl<'key, const CEILING: Priority, const CORE: CoreId> CoreCeilingLockKey<'key, CEILING, CORE> {
    /// # Safety
    /// The caller must be inside a ceiling section at `CEILING` on
    /// `CORE`.
    #[inline(always)]
    pub unsafe fn new() -> Self {
        CoreCeilingLockKey {
            _private: PhantomData,
        }
    }

    /// Type-erase the static `CORE` into a runtime field. The returned
    /// [`CeilingLockKey`] carries `core = CORE`.
    #[inline(always)]
    pub fn erase(self) -> CeilingLockKey<'key, CEILING> {
        CeilingLockKey {
            core: CORE,
            _private: PhantomData,
        }
    }
}
