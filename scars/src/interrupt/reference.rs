//! Interrupt handler reference types
//!
//! This module provides safe reference types for accessing interrupt handlers
//! and managing their lifecycle.

use super::{InterruptNumber, RawInterruptHandler};
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::hal::CoreId;
use crate::priority::Priority;
use crate::sync::lock::interrupt_lock::CoreInterruptLock;

/// Reference to an interrupt handler
#[derive(Copy, Clone)]
pub struct InterruptRef(&'static RawInterruptHandler);

impl InterruptRef {
    /// Create a new InterruptRef from a static reference
    #[allow(dead_code)]
    pub(crate) fn new(handler: &'static RawInterruptHandler) -> InterruptRef {
        InterruptRef(handler)
    }

    /// Create an InterruptRef from a raw pointer.
    ///
    /// # Safety
    ///
    /// `ptr` must point at a fully-constructed `RawInterruptHandler`
    /// living for `'static`, which no `&mut` reaches from then on — in
    /// particular its `core` field must be set, since [`Self::enable`] /
    /// [`Self::disable`] read it for the wrong-core check.
    #[allow(dead_code)]
    pub(crate) unsafe fn from_ptr(ptr: *const RawInterruptHandler) -> InterruptRef {
        // SAFETY: the caller's guarantee.
        InterruptRef(unsafe { &*ptr })
    }

    /// Core this interrupt handler is bound to.
    pub fn core(&self) -> CoreId {
        self.0.core
    }

    /// Get the base priority of this interrupt
    pub fn base_priority(&self) -> Priority {
        self.0.base_priority()
    }

    /// Get the interrupt number
    pub fn interrupt_number(&self) -> InterruptNumber {
        self.0.interrupt_number()
    }

    /// Whether the underlying handler has been attached (its vector
    /// slot is non-null). Trips `WrongCore` if called from a different
    /// core than the handler is bound to.
    pub fn is_attached(&self) -> bool {
        let handler = self.0;
        CoreInterruptLock::with_core(handler.core, |key| handler.is_attached(key))
    }

    /// Enable this interrupt. Trips `WrongCore` if called from a
    /// different core than the handler is bound to — NVIC writes are
    /// local-core only.
    pub fn enable(&self) {
        let handler = self.0;
        CoreInterruptLock::with_core(handler.core, |key| {
            if !handler.is_attached(key) {
                kernel_panic(&KernelPanic::HandlerNotAttached {
                    number: handler.interrupt_number(),
                });
            }
            handler.enable_interrupt(key);
        });
    }

    /// Disable this interrupt. Trips `WrongCore` if called from a
    /// different core than the handler is bound to.
    pub fn disable(&self) {
        let handler = self.0;
        CoreInterruptLock::with_core(handler.core, |key| {
            handler.disable_interrupt(key);
        });
    }

    /// The underlying `RawInterruptHandler`.
    #[allow(dead_code)]
    pub(crate) fn as_ref(&self) -> &'static RawInterruptHandler {
        self.0
    }
}
