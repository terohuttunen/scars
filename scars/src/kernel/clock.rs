use crate::priority::Priority;
use crate::{
    interrupt::{KernelInterruptHandlers, in_interrupt, interrupt_context},
    kernel::scheduler::Scheduler,
};

#[unsafe(no_mangle)]
pub(crate) unsafe fn _kernel_wakeup_handler() {
    /// Per-core kernel-timer interrupt context: each core's alarm runs
    /// in the handler bound to that core.
    static TIMER_INTERRUPT_HANDLERS: KernelInterruptHandlers =
        KernelInterruptHandlers::new(Priority::interrupt(crate::kernel::hal::ALARM_PRIORITY));

    // Read ahead of `interrupt_context`, which publishes the handler.
    let outermost = !in_interrupt();
    crate::kernel::tracing::isr_enter();
    let handler = TIMER_INTERRUPT_HANDLERS.local();
    unsafe {
        interrupt_context(handler, || {
            Scheduler::wakeup_scheduler_isr();
        });
    }
    crate::kernel::tracing::isr_return(outermost);
}
