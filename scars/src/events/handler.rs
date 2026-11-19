//! Event handlers: software interrupts raised by sending events.
//!
//! An [`EventHandler`] binds a closure to an interrupt priority and a
//! core. Sending it events queues it on that core, where the scheduler
//! runs the closure at that priority. Nothing else invokes it; a handler
//! has no hardware interrupt number of its own, which is the only way it
//! differs from an interrupt at the same priority.
//!
//! Both parameters are const generics. `PRIO` must be an interrupt
//! priority; a thread priority fails the assertion in
//! [`EventHandler::new`] at compile time. `CORE` names the core the
//! handler runs on and defaults to [`CoreId::DEFAULT`]; a send from any
//! core is routed to that one and delivered there.
//!
//! ```rust,ignore
//! type HandlerF = impl EventHandlerFn;
//! static HANDLER: EventHandler<{ Priority::interrupt(1) }, HandlerF> =
//!     EventHandler::new();
//!
//! #[scars::init]
//! #[define_opaque(HandlerF)]
//! fn init() {
//!     let sender = HANDLER.init().attach(|| { /* runs in interrupt context */ }).sender();
//!     sender.send_events(0x1);
//! }
//! ```
//!
//! On a target with more than one core, `CORE` selects where the handler
//! runs. It is declared and attached on whichever core executes `init`,
//! and runs on the core it names:
//!
//! ```rust,ignore
//! type BlinkF = impl EventHandlerFn;
//!
//! // `init` runs on core 0; this handler runs on core 1.
//! static BLINK: EventHandler<{ Priority::interrupt(1) }, BlinkF, { CoreId::new(1) }> =
//!     EventHandler::new();
//!
//! const TICK: Events = 1 << 0;
//!
//! #[scars::init]
//! #[define_opaque(BlinkF)]
//! fn init() {
//!     let sender = BLINK
//!         .init()
//!         .attach(|| {
//!             // Interrupt context on core 1, whichever core sent the event.
//!             debug_assert_eq!(CoreId::current(), CoreId::new(1));
//!         })
//!         .sender();
//!
//!     // Queued on core 1 and dispatched by that core's scheduler.
//!     sender.send_events(TICK);
//! }
//! ```
//!
//! [`CoreId::new`] asserts the index is below the khal's `NUM_CORES`, so
//! naming a core the target does not have fails to compile.
//!
//! The closure runs in interrupt context and must return; it cannot wait
//! for events or block on anything else. A scoped ceiling lock, an
//! interrupt lock or a spin lock it holds at its return raises
//! `RuntimeError::LockHeldAtHandlerReturn`.

use super::{builder::EventHandlerBuilder, raw::RawEventHandler};

use crate::kernel::hal::CoreId;
use crate::priority::Priority;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use static_cell::ConstStaticCell;

pub trait EventHandlerFn: FnMut() + Send + 'static {}

impl<F: FnMut() + Send + 'static> EventHandlerFn for F {}

/// Event handler and closure container
///
/// Event handlers are software interrupts
pub struct EventHandler<
    const PRIO: Priority,
    F: EventHandlerFn,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    handler: ConstStaticCell<RawEventHandler>,
    closure: UnsafeCell<MaybeUninit<F>>,
}

impl<const PRIO: Priority, F: EventHandlerFn, const CORE: CoreId> EventHandler<PRIO, F, CORE> {
    /// Fails compilation where evaluated for a `PRIO` other than an
    /// interrupt priority up to `MAX_INTERRUPT_PRIORITY`.
    const PRIO_SUPPORTED: () = {
        assert!(
            PRIO.is_interrupt(),
            "Event handler priority must be an interrupt priority"
        );
        assert!(
            PRIO.is_supported(),
            "Event handler priority must be at most MAX_INTERRUPT_PRIORITY"
        );
    };

    /// `PRIO` must be an interrupt priority up to
    /// `MAX_INTERRUPT_PRIORITY`; any other fails to compile.
    pub const fn new() -> EventHandler<PRIO, F, CORE> {
        let () = Self::PRIO_SUPPORTED;
        EventHandler {
            handler: ConstStaticCell::new(RawEventHandler::new(PRIO, CORE, Self::closure_wrapper)),
            closure: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// Claim the handler and return its builder. Panics on a second call.
    pub fn init(&'static self) -> EventHandlerBuilder<PRIO, F, CORE> {
        let handler = self.handler.take();
        // SAFETY: `closure` is `'static` and `closure_wrapper` casts the
        // pointer back to `F`.
        unsafe { handler.init(self.closure.get() as *mut ()) };
        let closure = unsafe { &mut *self.closure.get() };
        EventHandlerBuilder::new(handler, closure)
    }

    /// C-style wrapper function for the event handler closure
    ///
    /// Because EventHandler is generic on the closure type `F`, a unique wrapper
    /// function is generated for each closure. `closure_ptr` is the closure
    /// storage `init` installs as the handler's argument.
    pub(crate) fn closure_wrapper(closure_ptr: *mut ()) {
        let closure = unsafe { &mut *(closure_ptr as *mut F) };
        closure();
    }
}

/// `EventHandler::new` rejects a thread priority.
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::Priority;
/// use scars::events::EventHandler;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = EventHandler::<{ Priority::thread(1) }, fn()>::new();
/// }
/// ```
#[cfg(doctest)]
struct NewRejectsPrio;

unsafe impl<const PRIO: Priority, F: EventHandlerFn, const CORE: CoreId> Sync
    for EventHandler<PRIO, F, CORE>
{
}
