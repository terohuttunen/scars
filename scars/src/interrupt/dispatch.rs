//! Hardware interrupt entry point and interrupt-threshold control.

use super::{
    MAX_INTERRUPT_NUMBER, RawInterruptHandler, get_dispatched_vector, in_interrupt,
    interrupt_context,
};
use crate::fault::{KernelPanic, RuntimeError, handle_runtime_error, kernel_panic};
use crate::kernel::hal::{
    claim_interrupt, complete_interrupt, local_lock_depth, set_interrupt_threshold,
};
use crate::kernel::tracing;
use crate::priority::PriorityOpt;
use scars_khal::GetInterruptNumber;

unsafe extern "C" {
    static mut _isr_stack_start: u8;
}

/// Set the interrupt priority threshold based on ceiling priority.
///
/// For an interrupt-level ceiling, mask interrupts at that priority and
/// below. For a thread-level or absent ceiling, leave all interrupt
/// priorities deliverable.
///
/// # Safety
/// As [`InterruptController::set_interrupt_threshold`](scars_khal::InterruptController::set_interrupt_threshold),
/// for the threshold `ceiling` maps to.
pub(crate) unsafe fn set_ceiling_threshold(ceiling: PriorityOpt) {
    let threshold = match ceiling {
        PriorityOpt::Interrupt(prio) => Some(prio),
        PriorityOpt::Thread(_) | PriorityOpt::None => None,
    };
    // SAFETY: the caller's contract.
    unsafe { set_interrupt_threshold(threshold) };
}

/// Private kernel interrupt handler entry point
#[unsafe(no_mangle)]
pub(crate) unsafe fn _kernel_interrupt_handler() {
    // Read ahead of `interrupt_context`, which publishes this handler.
    let outermost = !in_interrupt();
    tracing::isr_enter();
    // SAFETY: the entry of the dispatch of an interrupt taken; the claim
    // is completed at its end.
    let claim = unsafe { claim_interrupt() };
    let interrupt_number = claim.get_interrupt_number();

    if interrupt_number > MAX_INTERRUPT_NUMBER as u16 {
        kernel_panic(&KernelPanic::InterruptNumberOutOfRange {
            number: interrupt_number,
        });
    }

    // SAFETY: this is the dispatch of `interrupt_number`, on the calling
    // core.
    let vector = unsafe { get_dispatched_vector(interrupt_number as u16) };
    if vector.handler_ptr.is_null() {
        // The exception context is not yet the kernel's interrupt
        // context, so the fault path runs directly.
        handle_runtime_error(&RuntimeError::UnattachedInterrupt {
            number: interrupt_number as u16,
        });
    }
    // SAFETY: the vector is attached, and `RawInterruptHandler::attach`
    // stores an `InterruptHandler::closure_wrapper`, which has this
    // signature.
    let handler_fn = unsafe {
        core::mem::transmute::<*const (), unsafe fn(*const RawInterruptHandler)>(vector.handler_ptr)
    };
    let context_ptr = vector.context_ptr as *mut _;

    // SAFETY: the vector pairs the wrapper with its `'static` handler,
    // whose context the wrapper runs in.
    unsafe {
        interrupt_context(context_ptr, || {
            let local_lock_depth = local_lock_depth();
            handler_fn(context_ptr);
            (*context_ptr).check_handler_return(local_lock_depth);
        });
    }

    // SAFETY: the claim of this dispatch, taken at its entry.
    unsafe { complete_interrupt(claim) };
    tracing::isr_return(outermost);
}
