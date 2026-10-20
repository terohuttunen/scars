use crate::thread::{ThreadInfo, ThreadRef};

mod internal {
    use crate::thread::{ThreadInfo, ThreadRef};
    #[allow(dead_code)]
    unsafe extern "Rust" {
        #[link_name = "_scars_trace_thread_new"]
        pub(super) fn thread_new(thread: ThreadRef);

        #[link_name = "_scars_trace_thread_exec_begin"]
        pub(super) fn thread_exec_begin(thread: ThreadRef);

        #[link_name = "_scars_trace_thread_exec_end"]
        pub(super) fn thread_exec_end(thread: ThreadRef);

        #[link_name = "_scars_trace_thread_ready_begin"]
        pub(super) fn thread_ready_begin(thread: ThreadRef);

        #[link_name = "_scars_trace_thread_ready_end"]
        pub(super) fn thread_ready_end(thread: ThreadRef);

        #[link_name = "_scars_trace_system_idle"]
        pub(super) fn system_idle();

        #[link_name = "_scars_trace_isr_enter"]
        pub(super) fn isr_enter();

        #[link_name = "_scars_trace_isr_exit"]
        pub(super) fn isr_exit();

        #[link_name = "_scars_trace_isr_exit_to_scheduler"]
        pub(super) fn isr_exit_to_scheduler();
    }
}

/// Trace a thread's start, ahead of its first ready trace.
#[allow(unused)]
#[inline(always)]
pub(crate) fn thread_new(thread: ThreadRef) {
    #[cfg(feature = "tracing")]
    unsafe {
        internal::thread_new(thread)
    }
}

/// Trace the switch to a thread other than the idle thread.
#[allow(unused)]
#[inline(always)]
pub(crate) fn thread_exec_begin(thread: ThreadRef) {
    #[cfg(feature = "tracing")]
    unsafe {
        internal::thread_exec_begin(thread)
    }
}

/// Trace the switch away from a thread other than the idle thread.
#[allow(unused)]
#[inline(always)]
pub(crate) fn thread_exec_end(thread: ThreadRef) {
    #[cfg(feature = "tracing")]
    unsafe {
        internal::thread_exec_end(thread)
    }
}

/// Trace a thread becoming ready: started or woken. A thread switched
/// away from while running stays ready and is not traced again.
#[allow(unused)]
#[inline(always)]
pub(crate) fn thread_ready_begin(thread: ThreadRef) {
    #[cfg(feature = "tracing")]
    unsafe {
        internal::thread_ready_begin(thread)
    }
}

/// Trace the current thread blocking, ahead of the switch away from it.
#[allow(unused)]
#[inline(always)]
pub(crate) fn thread_ready_end(thread: ThreadRef) {
    #[cfg(feature = "tracing")]
    unsafe {
        internal::thread_ready_end(thread)
    }
}

/// Trace the switch to the idle thread, which no thread trace names.
#[cfg(feature = "multithreading")]
#[inline(always)]
pub(crate) fn system_idle() {
    #[cfg(feature = "tracing")]
    unsafe {
        internal::system_idle()
    }
}

/// Trace the entry of a hardware interrupt or the kernel alarm, ahead
/// of its handler; `isr_return` traces its return.
#[inline(always)]
pub(crate) fn isr_enter() {
    #[cfg(feature = "tracing")]
    unsafe {
        internal::isr_enter()
    }
}

/// Trace the return of an interrupt `isr_enter` traced. `outermost`
/// says it preempted a thread. Such a return reaches the scheduler when
/// a reschedule is pending and neither a held preempt lock nor an
/// interrupt threshold holds off the service call that runs it; every
/// other return reaches the interrupted context.
#[inline(always)]
pub(crate) fn isr_return(outermost: bool) {
    #[cfg(feature = "tracing")]
    {
        if outermost
            && crate::kernel::scheduler::Scheduler::is_reschedule_pending()
            && crate::sync::lock::preempt_lock::is_preempt_allowed()
            && crate::kernel::hal::get_interrupt_threshold().is_none()
        {
            // SAFETY: a hook the application defines or the default.
            unsafe { internal::isr_exit_to_scheduler() }
        } else {
            // SAFETY: as above.
            unsafe { internal::isr_exit() }
        }
    }
    #[cfg(not(feature = "tracing"))]
    let _ = outermost;
}

#[unsafe(export_name = "_scars_default_trace_thread_new")]
fn default_thread_new(_thread: ThreadRef) {}

#[unsafe(export_name = "_scars_default_trace_thread_exec_begin")]
fn default_thread_exec_begin(_thread: ThreadRef) {}

#[unsafe(export_name = "_scars_default_trace_thread_exec_end")]
fn default_thread_exec_end(_thread: ThreadRef) {}

#[unsafe(export_name = "_scars_default_trace_thread_ready_begin")]
fn default_thread_ready_begin(_thread: ThreadRef) {}

#[unsafe(export_name = "_scars_default_trace_thread_ready_end")]
fn default_thread_ready_end(_thread: ThreadRef) {}

#[unsafe(export_name = "_scars_default_trace_system_idle")]
fn default_system_idle() {}

#[unsafe(export_name = "_scars_default_trace_isr_enter")]
fn default_isr_enter() {}

#[unsafe(export_name = "_scars_default_trace_isr_exit")]
fn default_isr_exit() {}

#[unsafe(export_name = "_scars_default_trace_isr_exit_to_scheduler")]
fn default_isr_exit_to_scheduler() {}
