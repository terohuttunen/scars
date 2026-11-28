//! Reference to an event handler.
//!
//! [`EventHandlerRef`] is the event-handler member of the kernel's
//! reference family, alongside [`ThreadRef`](crate::thread::ThreadRef)
//! and [`InterruptRef`](crate::interrupt::InterruptRef): a
//! `Copy` handle to a live handler, usable where the owning
//! `EventHandlerHandle` is not in scope.

use super::raw::RawEventHandler;
use crate::events::Events;
use crate::kernel::scheduler::Scheduler;
use crate::priority::Priority;
use core::pin::Pin;

/// Reference to an event handler
#[derive(Copy, Clone)]
pub struct EventHandlerRef(&'static RawEventHandler);

impl EventHandlerRef {
    pub(crate) fn new(handler: &'static RawEventHandler) -> EventHandlerRef {
        EventHandlerRef(handler)
    }

    /// Create an `EventHandlerRef` from a raw pointer.
    ///
    /// # Safety
    /// `ptr` must point at a `'static` event handler that no `&mut`
    /// reaches from then on.
    pub unsafe fn from_ptr(ptr: *const RawEventHandler) -> EventHandlerRef {
        // SAFETY: the caller's guarantee.
        EventHandlerRef(unsafe { &*ptr })
    }

    /// Get the base priority of this event
    pub fn base_priority(&self) -> Priority {
        self.0.priority()
    }

    /// Send events to this event handler
    ///
    /// This is the primary interface for triggering software interrupts (events).
    pub fn send_events(&self, events: Events) {
        Scheduler::send_event(Pin::static_ref(self.0), events);
    }

    /// Check if this handler has pending events
    pub fn has_pending_events(&self) -> bool {
        self.0.has_pending_events()
    }

    /// The underlying `RawEventHandler`.
    #[allow(dead_code)]
    pub(crate) fn as_ref(&self) -> &'static RawEventHandler {
        self.0
    }
}
