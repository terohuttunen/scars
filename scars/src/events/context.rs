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
/// `LocalStorage` (which may itself redirect to a storage group) while
/// the handler runs, and the interrupt's effective priority has the
/// event handler's priority as its base. Same-priority handlers are
/// mutually exclusive, so the set/restore pair is safe. Raises
/// `LockHeldAtHandlerReturn` when `f` returns holding a scoped ceiling
/// lock, an interrupt lock or a spin lock.
#[inline]
pub unsafe fn event_handler_context<R>(
    interrupt: &mut RawInterruptHandler,
    raw_ptr: *mut RawEventHandler,
    f: impl FnOnce() -> R,
) -> R {
    // SAFETY: the caller passes a `'static` event handler.
    let prev = unsafe { interrupt.switch_event_handler(raw_ptr) };

    let local_lock_depth = crate::kernel::hal::local_lock_depth();
    let rval = f();
    interrupt.check_handler_return(local_lock_depth);

    // SAFETY: `prev` is null or the `'static` event handler an
    // enclosing call installed.
    unsafe { interrupt.switch_event_handler(prev) };

    rval
}
