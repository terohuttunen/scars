//! Core interrupt handler implementation
//!
//! This module contains the RawInterruptHandler which represents the core hardware
//! interrupt handling infrastructure including priority management, lock handling,
//! and event configuration.

use super::{InterruptNumber, vector::InterruptVector};
use crate::events::raw::RawEventHandler;
use crate::kernel::hal::{CoreId, NUM_CORES, SERVICE_CALL_PRIORITY};
#[cfg(feature = "raii-locks")]
use crate::kernel::list::LinkedList;
use crate::local::LocalStorage;
use crate::priority::{AtomicPriority, AtomicPriorityOpt, Priority, PriorityOpt};
#[cfg(feature = "raii-locks")]
use crate::sync::lock::ceiling_lock::RawCeilingLock;
use crate::sync::lock::interrupt_lock::InterruptLockKey;
#[cfg(feature = "raii-locks")]
use crate::thread::LockListTag;

use crate::sync::atomic::{AtomicPtr, Ordering};
use crate::task::ExecutorHandle;
use crate::task::executor::RawExecutor;
use core::cell::{Cell, UnsafeCell};
#[cfg(feature = "raii-locks")]
use core::pin::Pin;

/// Core interrupt handler structure
#[repr(align(16))]
#[repr(C)]
pub(crate) struct RawInterruptHandler {
    intnum: InterruptNumber,
    base_priority: Priority,

    /// Core this handler is bound to. Set at construction from the
    /// wrapping `InterruptHandler<PRIO, F, CORE>`.
    pub core: CoreId,

    // Nesting ceiling lock priority
    pub(crate) nesting_lock_priority: AtomicPriorityOpt,
    /// The locks the handler and the event handlers it runs hold, which
    /// they track as they take them.
    #[cfg(feature = "track-locks")]
    pub(crate) lock_tracker: crate::kernel::lock_tracking::LockTracker,

    // Guarded (scoped) ceiling Lock priority
    #[cfg(feature = "raii-locks")]
    pub(crate) lock_priority: AtomicPriorityOpt,

    /// Effective priority: the maximum of the ceilings held and the base
    /// priority, which is the running event handler's priority while
    /// `current_event_handler` is set. Recomputed by `update_priority`
    /// whenever one of them changes, in the handler's own context.
    pub(crate) priority: AtomicPriority,

    // The kernel must keep track of owned ceiling locks also in interrupt handlers,
    // because the locks might be released in any order.
    #[cfg(feature = "raii-locks")]
    owned_locks: UnsafeCell<LinkedList<RawCeilingLock, LockListTag>>,

    /// Closure storage of this handler; set by `init`.
    closure_ptr: *const (),

    /// Local storage: the handler's own list, or a redirect to the list
    /// of the storage group the builder's `share_storage_with` joined.
    pub(crate) local_storage: LocalStorage,

    /// The executor that [`LocalExecutor`](crate::local::LocalExecutor)
    /// resolves in this handler's own context, outside a running event
    /// handler; null for none. Written by `set_executor` before the
    /// handler first runs; read in its context. `Relaxed` suffices: the
    /// handler first runs after its builder's `attach` sets its vector,
    /// which orders the store before the reads.
    executor: AtomicPtr<RawExecutor>,

    /// Pointer to the event handler currently executing on this
    /// interrupt (set/cleared by `events::context::event_handler_context`).
    /// Null when no event handler is running. Local storage dispatch on
    /// this interrupt picks the event handler's `LocalStorage` when set,
    /// otherwise this interrupt's own `local_storage`.
    pub(crate) current_event_handler: Cell<*const RawEventHandler>,
}

impl RawInterruptHandler {
    pub const fn new(prio: Priority, core: CoreId) -> RawInterruptHandler {
        RawInterruptHandler {
            intnum: 0,
            base_priority: prio,
            core,
            closure_ptr: core::ptr::null(),
            nesting_lock_priority: AtomicPriorityOpt::new(PriorityOpt::none()),
            #[cfg(feature = "track-locks")]
            lock_tracker: crate::kernel::lock_tracking::LockTracker::new(),
            #[cfg(feature = "raii-locks")]
            lock_priority: AtomicPriorityOpt::new(PriorityOpt::none()),
            priority: AtomicPriority::new(prio),
            #[cfg(feature = "raii-locks")]
            owned_locks: UnsafeCell::new(LinkedList::new()),
            local_storage: LocalStorage::new(),
            executor: AtomicPtr::new(core::ptr::null_mut()),
            current_event_handler: Cell::new(core::ptr::null()),
        }
    }

    /// # Safety
    /// `closure_ptr` must point at the `'static` value `closure_wrapper`
    /// casts it to.
    pub(crate) unsafe fn init(&mut self, intnum: InterruptNumber, closure_ptr: *const ()) {
        self.intnum = intnum;
        self.closure_ptr = closure_ptr;
    }

    pub fn interrupt_number(&self) -> InterruptNumber {
        self.intnum
    }

    pub fn base_priority(&self) -> Priority {
        self.base_priority
    }

    /// Closure storage of this handler.
    pub fn closure_ptr(&self) -> *const () {
        self.closure_ptr
    }

    /// `LocalStorage` to use for storage dispatch in this interrupt context.
    ///
    /// If an event handler is currently executing (set by
    /// `events::context::event_handler_context`), returns the event
    /// handler's `LocalStorage`. Otherwise returns this interrupt's own.
    pub fn current_local_storage(&'static self) -> &'static LocalStorage {
        let eh = self.current_event_handler.get();
        if eh.is_null() {
            &self.local_storage
        } else {
            // SAFETY: pointer was set by `event_handler_context` from a
            // `*mut RawEventHandler` referring to a 'static event handler.
            let eh: &'static RawEventHandler = unsafe { &*eh };
            eh.local_storage()
        }
    }

    /// Make `executor` the one that `LocalExecutor` resolves in this
    /// handler's own context.
    ///
    /// # Safety
    /// `executor` runs at this handler's priority on its core, so that
    /// the two never interleave; and the handler has not run yet.
    pub(crate) unsafe fn set_executor(&self, executor: ExecutorHandle) {
        let raw = executor.raw() as *const RawExecutor as *mut RawExecutor;
        self.executor.store(raw, Ordering::Relaxed);
    }

    /// The executor that `LocalExecutor` resolves in this interrupt
    /// context: the running event handler's, or this handler's own.
    pub(crate) fn current_executor(&self) -> Option<ExecutorHandle> {
        let event_handler = self.current_event_handler.get();
        // SAFETY: `current_event_handler` is null or set by
        // `switch_event_handler` to a `'static` event handler.
        if let Some(event_handler) = unsafe { event_handler.as_ref() } {
            return event_handler.executor();
        }
        let raw = self.executor.load(Ordering::Relaxed);
        // SAFETY: `set_executor` stores null or the address of a bound
        // `&'static RawExecutor`.
        unsafe { raw.as_ref().map(|raw| ExecutorHandle::from_raw(raw)) }
    }

    // Priority and lock management methods
    pub fn nesting_lock_priority(&self) -> PriorityOpt {
        self.nesting_lock_priority.load(Ordering::Acquire)
    }

    pub fn set_nesting_lock_priority(&self, prio: PriorityOpt) {
        self.nesting_lock_priority.store(prio, Ordering::Release);
        self.update_priority();
    }

    #[cfg(feature = "raii-locks")]
    pub fn lock_priority(&self) -> PriorityOpt {
        self.lock_priority.load(Ordering::Acquire)
    }

    #[cfg(feature = "raii-locks")]
    #[allow(dead_code)] // written only through `ceiling_lock_{acquired,released}`
    pub fn set_lock_priority(&self, prio: PriorityOpt) {
        self.lock_priority.store(prio, Ordering::Release);
    }

    /// Whether the threshold holds a running handler's own level: where
    /// the service call runs below every interrupt priority, the
    /// threshold alone masks interrupts, and `claim_interrupt` raises it
    /// to the handler's level. Otherwise the controller masks that level,
    /// and the threshold holds the ceilings alone.
    const fn threshold_holds_level() -> bool {
        SERVICE_CALL_PRIORITY.is_none()
    }

    /// The interrupt threshold the running context holds while it holds
    /// no ceiling. A running event handler's is its priority, which
    /// `process_pending_events` raises the threshold to. Otherwise it is
    /// the base priority's where the threshold holds the handler's level,
    /// and `None` where it does not. There, the service call runs below
    /// every interrupt priority, and its context's base, above every
    /// thread and below every interrupt, maps to `None`.
    fn floor(&self) -> PriorityOpt {
        // SAFETY: `current_event_handler` is null or set by
        // `switch_event_handler` to a `'static` event handler.
        if let Some(event_handler) = unsafe { self.current_event_handler.get().as_ref() } {
            return PriorityOpt::from(event_handler.priority());
        }
        if Self::threshold_holds_level() {
            PriorityOpt::from(self.base_priority)
        } else {
            PriorityOpt::none()
        }
    }

    /// The interrupt threshold of the running context: its floor, raised
    /// to the ceilings it holds, of its open nesting section and of its
    /// scoped locks.
    pub(crate) fn threshold(&self) -> PriorityOpt {
        let held = self.nesting_lock_priority();
        #[cfg(feature = "raii-locks")]
        let held = held.max(self.lock_priority());
        self.floor().max(held)
    }

    /// Raise `LockHeldAtHandlerReturn` when the handler running in this
    /// context returns holding a scoped ceiling lock, or the local lock
    /// through an interrupt or spin lock: a local-lock nesting other than
    /// `local_lock_depth`, the nesting at the handler's entry. In the
    /// handler's context, after its body.
    pub(crate) fn check_handler_return(&self, local_lock_depth: u32) {
        #[cfg(feature = "raii-locks")]
        if self.lock_priority().is_some() {
            crate::runtime_error!(RuntimeError::LockHeldAtHandlerReturn);
        }
        if crate::kernel::hal::local_lock_depth() != local_lock_depth {
            crate::runtime_error!(RuntimeError::LockHeldAtHandlerReturn);
        }
    }

    /// Get owned locks list (unsafe - caller must ensure proper synchronization)
    #[cfg(feature = "raii-locks")]
    #[allow(dead_code)]
    pub(crate) unsafe fn owned_locks(&self) -> &LinkedList<RawCeilingLock, LockListTag> {
        unsafe { &*self.owned_locks.get() }
    }

    /// Get mutable owned locks list (unsafe - caller must ensure proper synchronization)
    #[cfg(feature = "raii-locks")]
    #[allow(dead_code)]
    // `UnsafeCell` accessor: exclusivity is the caller's synchronization
    // obligation, not something `&self` can witness.
    #[allow(clippy::mut_from_ref)]
    pub(crate) unsafe fn owned_locks_mut(&self) -> &mut LinkedList<RawCeilingLock, LockListTag> {
        unsafe { &mut *self.owned_locks.get() }
    }

    /// Enable this interrupt at the hardware level. The lock key proves
    /// the caller holds the interrupt lock; it must be this handler's
    /// core's, since the controller's enable register is the local
    /// core's. Raises `WrongCore` otherwise.
    pub fn enable_interrupt(
        &self,
        key: crate::sync::lock::interrupt_lock::CoreInterruptLockKey<'_>,
    ) {
        key.check_core(self.core);
        crate::kernel::hal::enable_interrupt(self.intnum);
    }

    /// Disable this interrupt at the hardware level. Same `key`-core
    /// constraint as [`enable_interrupt`].
    pub fn disable_interrupt(
        &self,
        key: crate::sync::lock::interrupt_lock::CoreInterruptLockKey<'_>,
    ) {
        key.check_core(self.core);
        crate::kernel::hal::disable_interrupt(self.intnum);
    }

    /// Get a pointer to this interrupt handler
    #[allow(dead_code)] // only the ceiling lock takes this, so unused without `raii-locks`
    pub fn as_ptr(&self) -> *const RawInterruptHandler {
        self as *const RawInterruptHandler
    }

    /// Make `event_handler` the running event handler, or none for null,
    /// and return the previous one. Its priority is the base of the
    /// effective priority while it runs.
    ///
    /// # Safety
    /// `event_handler` is null or points at a `'static` event handler.
    pub(crate) unsafe fn switch_event_handler(
        &self,
        event_handler: *const RawEventHandler,
    ) -> *const RawEventHandler {
        let prev = self.current_event_handler.replace(event_handler);
        self.update_priority();
        prev
    }

    /// Update effective priority based on base, lock, and nesting lock priorities
    fn update_priority(&self) {
        let nesting_lock_priority = self.nesting_lock_priority.load(Ordering::SeqCst);

        // SAFETY: `current_event_handler` is null or set by
        // `switch_event_handler` to a `'static` event handler.
        let base_priority = match unsafe { self.current_event_handler.get().as_ref() } {
            Some(event_handler) => event_handler.priority(),
            None => self.base_priority,
        };
        let new_priority = base_priority.max_valid(nesting_lock_priority);
        #[cfg(feature = "raii-locks")]
        let new_priority = new_priority.max_valid(self.lock_priority.load(Ordering::SeqCst));

        self.priority.store(new_priority, Ordering::SeqCst);
    }

    /// Acquire a ceiling lock (unsafe - caller must ensure proper synchronization)
    #[cfg(feature = "raii-locks")]
    pub unsafe fn ceiling_lock_acquired(self: Pin<&Self>, lock: Pin<&RawCeilingLock>) {
        let mut locks = unsafe { Pin::new_unchecked(&mut *(self.owned_locks.get())) };
        locks.as_mut().insert_after(lock, |list_lock| {
            list_lock.ceiling_priority > lock.ceiling_priority
        });

        let lock_priority = locks
            .as_ref()
            .head()
            .map_or_else(PriorityOpt::none, |head| {
                PriorityOpt::from(head.ceiling_priority)
            });

        self.lock_priority.store(lock_priority, Ordering::SeqCst);
        self.update_priority();
    }

    /// Release a ceiling lock (unsafe - caller must ensure lock was acquired)
    #[cfg(feature = "raii-locks")]
    pub unsafe fn ceiling_lock_released(&self, lock: Pin<&RawCeilingLock>) {
        let mut locks = unsafe { Pin::new_unchecked(&mut *(self.owned_locks.get())) };
        locks.as_mut().remove(lock);

        let lock_priority = locks
            .as_ref()
            .head()
            .map_or_else(PriorityOpt::none, |head| {
                PriorityOpt::from(head.ceiling_priority)
            });

        self.lock_priority.store(lock_priority, Ordering::SeqCst);
        self.update_priority();
    }

    /// Raise nesting lock priority (returns previous priority)
    pub fn raise_nesting_lock_priority(&self, new_priority: Priority) -> PriorityOpt {
        let old_priority = self
            .nesting_lock_priority
            .swap(new_priority.into(), Ordering::SeqCst);

        if old_priority > new_priority.into() {
            crate::runtime_error!(crate::fault::RuntimeError::CeilingBelowPriority);
        }

        self.update_priority();
        old_priority
    }

    /// Get current effective priority (method version for compatibility)
    pub fn priority(&self) -> Priority {
        self.priority.load(Ordering::SeqCst)
    }

    /// Set the interrupt's vector, with this handler as the vector's
    /// context, and its priority. Raises `NotInThread` from
    /// interrupt context, `InterruptReserved` if the line is one of the
    /// khal's `KERNEL_INTERRUPTS`, and `InterruptAlreadyAttached` if the
    /// line has a vector on `CORE`; each leaves the line's priority
    /// unchanged.
    ///
    /// # Safety
    /// `handler` must be the wrapper for the closure type at
    /// `closure_ptr`, and `self` must be `'static`.
    pub unsafe fn attach<const CORE: CoreId>(
        &self,
        handler: unsafe fn(*const RawInterruptHandler),
        key: InterruptLockKey<'_, CORE>,
    ) {
        use super::set_interrupt_vector;
        use crate::kernel::hal::set_interrupt_priority;

        set_interrupt_vector(
            self.intnum,
            key.erase(),
            InterruptVector::new(handler, self as *const _),
        );

        // SAFETY: the line's handler is this one, attached at
        // `base_priority`.
        let _ = unsafe { set_interrupt_priority(self.intnum, self.base_priority.get_value()) };
    }

    pub fn is_attached(
        &self,
        key: crate::sync::lock::interrupt_lock::CoreInterruptLockKey<'_>,
    ) -> bool {
        key.check_core(self.core);
        super::get_interrupt_vector(self.intnum, key)
            .handler
            .is_some()
    }
}

unsafe impl Sync for RawInterruptHandler {}
unsafe impl Send for RawInterruptHandler {}

/// One kernel interrupt context per core, each bound to its core: the
/// alarm's and the service call's. A handler's interior cells
/// (`owned_locks`, `current_event_handler`, the priorities) belong to the
/// core whose entry uses it.
pub(crate) struct KernelInterruptHandlers([UnsafeCell<RawInterruptHandler>; NUM_CORES]);

// SAFETY: `local` alone reaches the handlers, and it selects the calling
// core's, so a core's handler is reached on that core alone.
unsafe impl Sync for KernelInterruptHandlers {}

impl KernelInterruptHandlers {
    /// One handler at `priority` per core.
    pub(crate) const fn new(priority: Priority) -> KernelInterruptHandlers {
        let handlers = [const {
            UnsafeCell::new(RawInterruptHandler::new(
                Priority::interrupt(0),
                CoreId::DEFAULT,
            ))
        }; NUM_CORES];
        let mut core = 0;
        while core < NUM_CORES {
            // SAFETY: `handlers` is this function's own; the write
            // replaces a handler that holds nothing to release, and
            // `core` is below `NUM_CORES`.
            unsafe {
                handlers[core].get().write(RawInterruptHandler::new(
                    priority,
                    CoreId::from_u8_unchecked(core as u8),
                ));
            }
            core += 1;
        }
        KernelInterruptHandlers(handlers)
    }

    /// The calling core's handler.
    pub(crate) fn local(&self) -> *mut RawInterruptHandler {
        self.0[CoreId::current().as_usize()].get()
    }
}
