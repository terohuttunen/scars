use super::{InterruptNumber, MAX_INTERRUPT_NUMBER, RawInterruptHandler, in_interrupt};
use crate::cell::LockedCell;
use crate::kernel::hal::{CoreId, KERNEL_INTERRUPTS, NUM_CORES};
use crate::sync::lock::interrupt_lock::{CoreInterruptLock, CoreInterruptLockKey};

/// The interrupt vectors of every core, one table per core. `get` and
/// `set` select the table of their key's core; `get_dispatched` reads the
/// calling core's table for the dispatch of an interrupt.
struct VectorTable(
    [LockedCell<[InterruptVector; MAX_INTERRUPT_NUMBER + 1], CoreInterruptLock>; NUM_CORES],
);

// SAFETY: `get`, `set` and `get_dispatched` alone reach the tables. `get`
// and `set` select the table of their key's core; a key proves the
// interrupt lock held on its core, so they reach a core's table on that
// core alone, with its interrupts masked. `get_dispatched` reads the
// calling core's table in the dispatch of an interrupt, and `set` runs
// outside interrupt context, so no write preempts that read, and the read
// cannot run inside a write, which masks the core's interrupts.
unsafe impl Sync for VectorTable {}

impl VectorTable {
    const fn new() -> VectorTable {
        VectorTable(
            [const { LockedCell::new([InterruptVector::empty(); MAX_INTERRUPT_NUMBER + 1]) };
                NUM_CORES],
        )
    }

    fn get(&self, number: InterruptNumber, key: CoreInterruptLockKey<'_>) -> InterruptVector {
        self.0[key.core.as_usize()].as_array_of_cells()[number as usize].get(key)
    }

    /// Raises `InterruptHandlerViolation` from interrupt context,
    /// `KernelInterrupt` if `number` is one of the khal's
    /// `KERNEL_INTERRUPTS`, and `InterruptAlreadyAttached` if the entry for
    /// `number` is not empty.
    fn set(&self, number: InterruptNumber, key: CoreInterruptLockKey<'_>, vector: InterruptVector) {
        if in_interrupt() {
            crate::runtime_error!(RuntimeError::InterruptHandlerViolation);
        }
        if KERNEL_INTERRUPTS.contains(&number) {
            crate::runtime_error!(RuntimeError::KernelInterrupt { number });
        }
        let entry = &self.0[key.core.as_usize()].as_array_of_cells()[number as usize];
        // Under the interrupt lock `key` proves held: another `set` of
        // `number` on this core cannot run between the check and the write.
        if !entry.get(key).is_empty() {
            crate::runtime_error!(RuntimeError::InterruptAlreadyAttached { number });
        }
        entry.set(key, vector)
    }

    /// The calling core's entry for `number`, read without the interrupt
    /// lock.
    ///
    /// # Safety
    /// Called by the dispatch of an interrupt on the calling core.
    unsafe fn get_dispatched(&self, number: InterruptNumber) -> InterruptVector {
        let table = self.0[CoreId::current().as_usize()].as_ptr();
        // SAFETY: the caller runs in the dispatch of an interrupt, which
        // no write of this table preempts and which no write surrounds;
        // see the `Sync` impl.
        unsafe { (*table)[number as usize] }
    }
}

static INTERRUPT_VECTORS: VectorTable = VectorTable::new();

/// Get the interrupt vector for `number` on the core named by `key`.
pub(crate) fn get_interrupt_vector(
    number: InterruptNumber,
    key: CoreInterruptLockKey<'_>,
) -> InterruptVector {
    INTERRUPT_VECTORS.get(number, key)
}

/// The interrupt vector for `number` on the calling core, read without
/// the interrupt lock.
///
/// # Safety
/// Called by the dispatch of interrupt `number` on the calling core.
pub(crate) unsafe fn get_dispatched_vector(number: InterruptNumber) -> InterruptVector {
    // SAFETY: the caller's guarantee.
    unsafe { INTERRUPT_VECTORS.get_dispatched(number) }
}

/// Set the interrupt vector for `number` on the core named by `key`.
/// Raises `InterruptHandlerViolation` from interrupt context,
/// `KernelInterrupt` if `number` is one of the khal's
/// `KERNEL_INTERRUPTS`, and `InterruptAlreadyAttached` if `number` has a
/// vector on that core.
pub(crate) fn set_interrupt_vector(
    number: InterruptNumber,
    key: CoreInterruptLockKey<'_>,
    vector: InterruptVector,
) {
    INTERRUPT_VECTORS.set(number, key, vector)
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
