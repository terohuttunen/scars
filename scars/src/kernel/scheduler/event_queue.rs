//! Pending event-handler queue: interrupt-priority event handlers with
//! events to run, queued from any context or core and run by the
//! owning core's service call, each at its own priority in its own
//! context.
//!
//! The queue is MPSC and holds each handler at most once: a send to a
//! queued handler adds to its pending events and leaves it queued. The
//! drain runs outside the preempt lock; a handler runs with the
//! interrupt threshold raised to its priority, which is the ceiling
//! its closure-scoped locks rely on.

use crate::events::context::event_handler_context;
use crate::events::{Events, raw::RawEventHandler};
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::atomic_queue::AtomicQueue;
use crate::kernel::list::LinkedListTag;
use crate::sync::atomic::{AtomicBool, Ordering};
use core::pin::Pin;

use crate::kernel::hal::CoreId;

use super::{Scheduler, hal};

/// Tag of the pending-events link in [`RawEventHandler`].
pub struct PendingNotifyTag {}

impl LinkedListTag for PendingNotifyTag {}

/// One core's queue of event handlers with events to run.
pub struct PendingEventsQueue {
    /// A handler has been queued since the last drain. Stored `Release`
    /// by `queue_event_handler` after the push and taken `AcqRel` by the
    /// drain's loop condition, so the drain observes the pushed handler
    /// and a push during a drain re-runs the loop.
    events_pending: AtomicBool,
    queue: AtomicQueue<RawEventHandler, PendingNotifyTag>,
}

impl PendingEventsQueue {
    pub const fn new() -> Self {
        Self {
            events_pending: AtomicBool::new(false),
            queue: AtomicQueue::new(),
        }
    }

    /// Queue `handler` when it is not queued. Any context, any core.
    pub fn queue_event_handler(&'static self, handler: Pin<&'static RawEventHandler>) {
        // A handler queued already stays as it is. The push's claim swap
        // orders the caller's add to its pending events before the run
        // that follows the handler's pop.
        let _ = self.queue.try_push_back(handler);
        self.events_pending.store(true, Ordering::Release);
    }

    /// Run every queued handler in its own context at its priority.
    /// Runs in the service call, outside the preempt lock. Bounded by
    /// the queued handlers plus those queued during the drain.
    pub fn process_pending_events(&'static self) {
        use crate::interrupt::interrupt_context;
        use crate::kernel::hal;

        let interrupt = match crate::interrupt::current_interrupt() {
            // SAFETY: the service call's own handler, live for the call.
            // Shared: the handlers it runs reach it through the
            // current-interrupt slot, and its state is in cells.
            Some(interrupt) => unsafe { interrupt.as_ref() },
            _ => kernel_panic(&KernelPanic::ServiceCallContext),
        };

        while self.events_pending.swap(false, Ordering::AcqRel) {
            while let Some(pending_event_handler) = self.queue.pop_front() {
                let saved_threshold = hal::get_interrupt_threshold();

                let interrupt_priority = pending_event_handler.get_ref().priority();
                if let crate::priority::Priority::Interrupt(prio) = interrupt_priority {
                    // SAFETY: the threshold rises to the priority of the
                    // handler about to run, which holds no ceiling yet.
                    unsafe { hal::set_interrupt_threshold(Some(prio)) };
                }

                // SAFETY: `interrupt` is the service call's own handler
                // and `pending_event_handler` is `'static`; the single
                // drain of the core runs one execution at a time.
                unsafe {
                    event_handler_context(
                        interrupt,
                        &*pending_event_handler as *const _
                            as *mut crate::events::raw::RawEventHandler,
                        || {
                            pending_event_handler.execute();
                        },
                    );
                }

                // SAFETY: the threshold read before the handler ran,
                // whose sections have ended at its return.
                unsafe { hal::set_interrupt_threshold(saved_threshold) };
            }
        }
    }
}

// SAFETY: the queue is atomic and the flag is an atomic; handlers are
// `'static`.
unsafe impl Sync for PendingEventsQueue {}

impl Scheduler {
    /// Add `events` to `handler`'s pending set and, for an
    /// interrupt-priority handler, queue it on its core. A
    /// thread-priority handler is run by the thread that waits on it.
    /// Any context, any core.
    pub(crate) fn send_event(
        handler: Pin<&'static RawEventHandler>,
        events: crate::events::Events,
    ) {
        handler.add_pending_events(events);

        if handler.priority().is_interrupt() {
            Self::queue_pending_events(handler);
        }
    }

    /// Queue `event_handler` on its core and pend that core's service
    /// call. The handler's threshold and local storage are per-core, so
    /// it runs where it is bound. Any context, any core.
    pub(crate) fn queue_pending_events(event_handler: Pin<&'static RawEventHandler>) {
        let target = event_handler.core;
        let (_, pending_events) = Scheduler::queues_of(target);
        pending_events.queue_event_handler(event_handler);
        if target != CoreId::current() {
            hal::pend_service_call_on(target);
        } else {
            hal::pend_service_call();
        }
    }
}
