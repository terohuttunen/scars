use crate::priority::Priority;
use crate::sync::atomic::{AtomicUsize, Ordering};
use crate::sync::lock::preempt_lock::CorePreemptLockKey;
use crate::{
    interrupt::{
        RawInterruptHandler, in_interrupt, interrupt_context, restore_current_interrupt,
        switch_current_interrupt,
    },
    kernel::scheduler::Scheduler,
};
use core::cell::SyncUnsafeCell;
use core::ops::{Add, Mul, Sub};
use critical_section::CriticalSection;

#[unsafe(no_mangle)]
pub(crate) unsafe fn _kernel_wakeup_handler() {
    /// Per-core kernel-timer interrupt context: each core's alarm runs
    /// in the handler bound to that core.
    static TIMER_INTERRUPT_HANDLERS: [SyncUnsafeCell<RawInterruptHandler>;
        crate::kernel::hal::NUM_CORES] = RawInterruptHandler::per_core(Priority::interrupt(0));

    let handler = TIMER_INTERRUPT_HANDLERS[crate::kernel::hal::CoreId::current().as_usize()].get();
    unsafe {
        interrupt_context(handler, || {
            Scheduler::wakeup_scheduler_isr();
        });
    }
}
