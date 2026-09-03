//! The pending event set owned by an event handler.
//!
//! Bits accumulate here as senders set them and are cleared by the wait
//! or handler that takes them. Every operation is a single atomic, so
//! producers on any core and in any context need no lock.

use crate::events::{AtomicEvents, Events};
use crate::sync::atomic::Ordering;

/// Atomic set of pending event flags.
#[repr(C)]
pub struct PendingEvents {
    pub(crate) pending_events: AtomicEvents,
}

impl PendingEvents {
    pub const fn new() -> PendingEvents {
        PendingEvents {
            pending_events: AtomicEvents::new(0),
        }
    }

    /// Add events to the pending set
    pub fn add_pending_events(&self, events: Events) {
        self.pending_events.fetch_or(events, Ordering::SeqCst);
    }

    /// Check if there are pending events
    pub fn has_pending_events(&self) -> bool {
        self.pending_events.load(Ordering::SeqCst) != 0
    }

    /// Peek at pending events without consuming them
    pub fn peek_pending_events(&self) -> Events {
        self.pending_events.load(Ordering::SeqCst)
    }

    /// Clear `events` if every one of them is pending, in one atomic step,
    /// and return whether they were. A partly pending set is left as it is,
    /// so a concurrent taker cannot leave this one with an incomplete set.
    pub fn take_all(&self, events: Events) -> bool {
        self.pending_events
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |pending| {
                (pending & events == events).then_some(pending & !events)
            })
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn take_all_takes_only_a_complete_set() {
        let pending = PendingEvents::new();
        pending.add_pending_events(0b011);

        assert!(!pending.take_all(0b111));
        assert_eq!(pending.peek_pending_events(), 0b011);

        assert!(pending.take_all(0b011));
        assert_eq!(pending.peek_pending_events(), 0);
    }

    #[test_case]
    fn take_all_leaves_bits_outside_the_set() {
        let pending = PendingEvents::new();
        pending.add_pending_events(0b111);

        assert!(pending.take_all(0b101));
        assert_eq!(pending.peek_pending_events(), 0b010);
    }
}
