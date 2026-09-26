use super::{InterruptNumber, MAX_INTERRUPT_NUMBER, RawInterruptHandler, in_interrupt};
use crate::cell::LockedCell;
use crate::kernel::hal::{CoreId, NUM_CORES};
use crate::sync::lock::interrupt_lock::{CoreInterruptLock, CoreInterruptLockKey};

/// One vector table per core. `set_interrupt_vector` writes a core's
/// table outside interrupt context, under that core's interrupt lock;
/// `get_dispatched_vector` reads it in the dispatch of an interrupt.
static INTERRUPT_VECTORS: [LockedCell<
    [InterruptVector; MAX_INTERRUPT_NUMBER + 1],
    CoreInterruptLock,
>; NUM_CORES] = [const {
    LockedCell::new(
        [InterruptVector {
            handler_ptr: core::ptr::null(),
            context_ptr: core::ptr::null(),
        }; MAX_INTERRUPT_NUMBER + 1],
    )
}; NUM_CORES];

/// Get the interrupt vector for `number` on the core named by `key`.
pub(crate) fn get_interrupt_vector(
    number: InterruptNumber,
    key: CoreInterruptLockKey<'_>,
) -> InterruptVector {
    INTERRUPT_VECTORS[key.core.as_usize()].as_array_of_cells()[number as usize].get(key)
}

/// The interrupt vector for `number` on the calling core, read without
/// the interrupt lock.
///
/// # Safety
/// Called by the dispatch of interrupt `number` on the calling core.
pub(crate) unsafe fn get_dispatched_vector(number: InterruptNumber) -> InterruptVector {
    let table = INTERRUPT_VECTORS[CoreId::current().as_usize()].as_ptr();
    // SAFETY: `set_interrupt_vector` runs outside interrupt context and
    // masks the core's interrupts while it writes, so no write preempts
    // the caller's dispatch and the dispatch does not run inside a write.
    unsafe { (*table)[number as usize] }
}

/// Set the interrupt vector for `number` on the core named by `key`.
/// Raises `InterruptHandlerViolation` from interrupt context.
pub(crate) fn set_interrupt_vector(
    number: InterruptNumber,
    key: CoreInterruptLockKey<'_>,
    vector: InterruptVector,
) {
    if in_interrupt() {
        crate::runtime_error!(RuntimeError::InterruptHandlerViolation);
    }
    INTERRUPT_VECTORS[key.core.as_usize()].as_array_of_cells()[number as usize].set(key, vector)
}

/// Interrupt vector entry for hardware dispatch
#[repr(C)]
#[derive(Copy, Clone)]
pub struct InterruptVector {
    pub(crate) handler_ptr: *const (),
    pub(crate) context_ptr: *const RawInterruptHandler,
}

// SAFETY: `handler_ptr` is a wrapper function or null and `context_ptr`
// a `'static` handler or null, per `RawInterruptHandler::attach`; both
// are valid from any context.
unsafe impl Send for InterruptVector {}

impl InterruptVector {
    /// Create a new interrupt vector entry
    pub(crate) const fn new(
        handler_ptr: *const (),
        context_ptr: *const RawInterruptHandler,
    ) -> Self {
        Self {
            handler_ptr,
            context_ptr,
        }
    }

    /// Create an empty interrupt vector entry
    pub const fn empty() -> Self {
        Self {
            handler_ptr: core::ptr::null(),
            context_ptr: core::ptr::null(),
        }
    }

    /// Check if this vector entry is empty
    pub fn is_empty(&self) -> bool {
        self.handler_ptr.is_null() || self.context_ptr.is_null()
    }
}
