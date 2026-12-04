//! Type-erased handle for delivering [`Events`] to a sender source
//! (an event handler or a thread).

use crate::events::Events;
use crate::priority::Priority;

/// `Copy` handle that delivers events to whatever produced it.
#[derive(Copy, Clone)]
pub struct EventSender {
    target: &'static dyn EventReceiver,
}

impl EventSender {
    /// Construct a sender for an [`EventReceiver`] implementor.
    #[inline]
    pub const fn from_receiver<R: EventReceiver>(receiver: &'static R) -> Self {
        Self { target: receiver }
    }

    /// Deliver `events` to the underlying source.
    #[inline]
    pub fn send_events(&self, events: Events) {
        self.target.send_events(events);
    }

    /// Returns `true` if the source has events pending consumption.
    #[inline]
    pub fn has_pending_events(&self) -> bool {
        self.target.has_pending_events()
    }

    /// Base priority of the source.
    #[inline]
    pub fn base_priority(&self) -> Priority {
        self.target.base_priority()
    }
}

/// A `'static` source that can produce an [`EventSender`], which
/// reaches it as a `dyn EventReceiver`.
///
/// `Sync`: the sender is `Send` and `Sync`, and reaches the receiver from
/// every context it is sent to.
pub trait EventReceiver: Sync + 'static {
    fn send_events(&'static self, events: Events);
    fn has_pending_events(&self) -> bool;
    fn base_priority(&self) -> Priority;

    /// Cheap, copyable handle that delivers events to this receiver.
    fn sender(&'static self) -> EventSender
    where
        Self: Sized,
    {
        EventSender::from_receiver(self)
    }
}

/// An [`EventSender`] reaches its receiver from every context it is
/// sent to, so a receiver that is not `Sync` produces none.
///
/// ```compile_fail,E0277
/// #![no_std]
/// #![no_main]
///
/// use core::cell::Cell;
/// use scars::Priority;
/// use scars::events::{EventReceiver, EventSender, Events};
/// use static_cell::StaticCell;
///
/// struct Counter(Cell<u32>);
///
/// impl EventReceiver for Counter {
///     fn send_events(&'static self, _events: Events) {
///         self.0.set(self.0.get() + 1);
///     }
///
///     fn has_pending_events(&self) -> bool {
///         false
///     }
///
///     fn base_priority(&self) -> Priority {
///         Priority::thread(1)
///     }
/// }
///
/// static COUNTER: StaticCell<Counter> = StaticCell::new();
///
/// #[unsafe(no_mangle)]
/// fn share() -> EventSender {
///     COUNTER.init(Counter(Cell::new(0))).sender()
/// }
/// ```
#[cfg(doctest)]
struct ReceiverIsSync;
