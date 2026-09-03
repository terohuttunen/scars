//! Event handler execution context.
//!
//! An event handler runs inside the service call's interrupt context but
//! needs its own identity while it does, so that local-storage lookups
//! resolve to the handler's namespace rather than the interrupt's.

use super::raw::RawEventHandler;
use crate::interrupt::RawInterruptHandler;

/// Execute code in event handler context with proper context switching.
///
/// Sets `interrupt.current_event_handler` to the running event handler
/// for the duration of `f`, then restores the previous value. Local
/// storage dispatch on this interrupt picks the event handler's
/// `LocalStorage` (which may itself redirect via `share_with`) while
/// the handler runs. Same-priority handlers are mutually exclusive, so
/// the set/restore pair is safe.
#[inline]
pub unsafe fn event_handler_context<R>(
    interrupt: &mut RawInterruptHandler,
    raw_ptr: *mut RawEventHandler,
    f: impl FnOnce() -> R,
) -> R {
    let prev = interrupt.current_event_handler.replace(raw_ptr);

    let rval = f();

    interrupt.current_event_handler.set(prev);

    rval
}
