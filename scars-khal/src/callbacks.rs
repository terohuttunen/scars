use super::CoreController;

mod private {
    unsafe extern "Rust" {
        pub unsafe fn _kernel_wakeup_handler();

        pub unsafe fn _kernel_interrupt_handler();

        pub unsafe fn _kernel_syscall_handler(
            id: usize,
            arg0: usize,
            arg1: usize,
            arg2: usize,
        ) -> usize;

        pub unsafe fn _hardware_exception_handler(error: *const ()) -> !;

        pub unsafe fn _current_thread_context() -> *const ();

        pub unsafe fn _kernel_service_call_handler();

        pub unsafe fn _start_kernel() -> !;
    }
}

pub trait KernelCallbacks<Context, Exception> {
    #[inline(always)]
    unsafe fn kernel_wakeup_handler() {
        unsafe { private::_kernel_wakeup_handler() }
    }

    /// This function is called by the kernel hardware abstraction layer when an
    /// interrupt is pending. A pending interrupt is claimed by the kernel interrupt
    /// handler and completed before returning from this function.
    #[inline(always)]
    unsafe fn kernel_interrupt_handler() {
        unsafe { private::_kernel_interrupt_handler() }
    }

    #[inline(always)]
    unsafe fn kernel_syscall_handler(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        unsafe { private::_kernel_syscall_handler(id, arg0, arg1, arg2) }
    }

    /// Report the processor fault `error` through the kernel's fault path.
    ///
    /// # Safety
    /// `Exception` is the `HardwareError` of the khal the kernel is built
    /// with, which the kernel reads `error` as.
    #[inline(always)]
    unsafe fn kernel_exception_handler(error: &Exception) -> ! {
        // SAFETY: the caller's contract.
        unsafe { private::_hardware_exception_handler(error as *const Exception as *const ()) }
    }

    /// Called by the HAL when the service call executes at lowest interrupt priority.
    /// Used for deferred kernel operations like event processing and context switching.
    #[inline(always)]
    unsafe fn kernel_service_call_handler() {
        unsafe { private::_kernel_service_call_handler() }
    }

    /// Start the kernel on the calling core: install its scheduler and
    /// run its idle thread.
    ///
    /// # Safety
    /// Called once per core, by the khal's entry point of that core: on
    /// the default core once the khal has brought up the hardware the
    /// kernel takes, on another core once the default core has launched
    /// it.
    #[inline(always)]
    unsafe fn start_kernel() -> ! {
        unsafe { private::_start_kernel() }
    }
}

impl<T> KernelCallbacks<T::Context, T::HardwareError> for T where T: CoreController {}
