//! Core event handler implementation

use super::pending::PendingEvents;
use super::sender::EventReceiver;
use crate::events::Events;
use crate::kernel::atomic_queue::AtomicNode;
use crate::kernel::hal::CoreId;
use crate::kernel::scheduler::Scheduler;
use crate::kernel::scheduler::event_queue::PendingNotifyTag;
use crate::local::LocalStorage;
use crate::priority::Priority;

use crate::sync::atomic::{AtomicPtr, Ordering};
use crate::task::ExecutorHandle;
use crate::task::executor::RawExecutor;
use core::pin::Pin;

/// Core event handler structure
#[repr(align(16))]
#[repr(C)]
pub struct RawEventHandler {
    priority: Priority,

    /// Core this handler is bound to. Set at construction from the
    /// wrapping `EventHandler<PRIO, F, CORE>`.
    pub core: CoreId,

    /// The handler function to call when an event is received.
    handler_fn: fn(*mut ()),
    /// Argument passed to `handler_fn`; set by `init`.
    arg_ptr: *mut (),

    /// Node for pending event processing queue
    pub(crate) pending_event_processing_node: AtomicNode<RawEventHandler, PendingNotifyTag>,

    pub(crate) local_storage: LocalStorage,

    /// The executor that [`LocalExecutor`](crate::local::LocalExecutor)
    /// resolves in this handler's context; null for none. Written by
    /// `set_executor` before the handler first runs; read in its context.
    /// `Relaxed` suffices: the handler first runs after its builder's
    /// final call makes it reachable, which orders the store before the
    /// reads.
    executor: AtomicPtr<RawExecutor>,

    pending: PendingEvents,
}

impl RawEventHandler {
    /// The kernel calls `handler_fn` from the handler's interrupt context
    /// whenever events reach the handler.
    pub const fn new(priority: Priority, core: CoreId, handler_fn: fn(*mut ())) -> RawEventHandler {
        RawEventHandler {
            priority,
            core,
            handler_fn,
            arg_ptr: core::ptr::null_mut(),
            pending_event_processing_node: AtomicNode::new(),
            local_storage: LocalStorage::new(),
            executor: AtomicPtr::new(core::ptr::null_mut()),
            pending: PendingEvents::new(),
        }
    }

    pub fn priority(&self) -> Priority {
        self.priority
    }

    pub(crate) fn execute(&self) {
        (self.handler_fn)(self.arg_ptr)
    }

    /// Add events to this interrupt's pending set
    pub fn add_pending_events(&self, events: crate::events::Events) {
        self.pending.add_pending_events(events);
    }

    /// Check if there are pending events
    pub fn has_pending_events(&self) -> bool {
        self.pending.has_pending_events()
    }

    /// Add `events` to the handler's pending events and queue the
    /// handler for dispatch.
    #[inline(never)]
    pub fn send_events(&'static self, events: Events) {
        self.pending.add_pending_events(events);
        Scheduler::queue_pending_events(Pin::static_ref(self));
    }

    /// Make `executor` the one that `LocalExecutor` resolves in this
    /// handler's context.
    ///
    /// # Safety
    /// `executor` polls in this handler's context, or runs at its
    /// priority on its core, so that the two never interleave; and the
    /// handler has not run yet.
    pub(crate) unsafe fn set_executor(&self, executor: ExecutorHandle) {
        let raw = executor.raw() as *const RawExecutor as *mut RawExecutor;
        self.executor.store(raw, Ordering::Relaxed);
    }

    /// The executor that `LocalExecutor` resolves in this handler's
    /// context, if `set_executor` installed one.
    pub(crate) fn executor(&self) -> Option<ExecutorHandle> {
        let raw = self.executor.load(Ordering::Relaxed);
        // SAFETY: `set_executor` stores null or the address of a bound
        // `&'static RawExecutor`.
        unsafe { raw.as_ref().map(|raw| ExecutorHandle::from_raw(raw)) }
    }

    /// Get the embedded local storage slot for this event handler.
    pub fn local_storage(&self) -> &LocalStorage {
        &self.local_storage
    }

    /// Get a pointer to this interrupt handler
    pub fn as_ptr(&self) -> *const RawEventHandler {
        self as *const RawEventHandler
    }

    /// Peek at pending events without consuming them
    pub fn peek_pending_events(&self) -> Events {
        self.pending.peek_pending_events()
    }

    /// Consume (clear) specific events atomically and return what was consumed
    ///
    /// This atomically clears the specified event bits and returns the events
    /// that were actually pending (intersection of pending and requested).
    pub fn consume_events(&self, events: Events) -> Events {
        // Atomically read current and clear the requested bits
        let prev = self
            .pending
            .pending_events
            .fetch_and(!events, Ordering::SeqCst);
        // Return only the events that were actually pending
        prev & events
    }

    /// Consume `events` only if all of them are pending, atomically; see
    /// [`PendingEvents::take_all`].
    pub fn consume_all_events(&self, events: Events) -> bool {
        self.pending.take_all(events)
    }

    /// # Safety
    /// `arg_ptr` must point at the `'static` value `handler_fn` casts it
    /// to, sound to access from the handler's interrupt context.
    pub(crate) unsafe fn init(&mut self, arg_ptr: *mut ()) {
        self.arg_ptr = arg_ptr;
    }
}

unsafe impl Sync for RawEventHandler {}
unsafe impl Send for RawEventHandler {}

impl EventReceiver for RawEventHandler {
    fn send_events(&'static self, events: Events) {
        Self::send_events(self, events)
    }
    fn has_pending_events(&self) -> bool {
        Self::has_pending_events(self)
    }
    fn base_priority(&self) -> Priority {
        self.priority()
    }
}

// Support impl for pending event processing
// Implementation block for atomic queue functionality
crate::kernel::atomic_queue::impl_atomic_linked!(
    pending_event_processing_node,
    RawEventHandler,
    PendingNotifyTag
);
