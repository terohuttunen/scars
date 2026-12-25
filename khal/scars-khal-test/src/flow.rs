use crate::context::TestContext;
use crate::error::TestErrorKind;
use crate::{TestHal, hal};
use core::sync::atomic::Ordering;
use scars_khal::*;

/// The memory of a thread stack, the test khal's
/// `CoreController::StackMemory`: `SIZE` bytes aligned to 16, the host
/// ABI's stack alignment.
#[repr(C, align(16))]
pub struct StackMemory<const SIZE: usize>([u8; SIZE]);

impl CoreController for TestHal {
    type StackMemory<const SIZE: usize> = StackMemory<SIZE>;
    const MIN_STACK_SIZE: usize = 0;
    const DEFAULT_IDLE_THREAD_STACK_SIZE: usize = 16384;
    type Context = TestContext;
    type HardwareError = TestErrorKind;
    /// `pump` runs the service call with the threshold unmasked, below
    /// every interrupt priority.
    const SERVICE_CALL_PRIORITY: Option<u8> = None;

    const NUM_CORES: usize = 1;

    #[inline(always)]
    fn current_core_id() -> u8 {
        0
    }

    #[inline(always)]
    fn pend_service_call_on(_core: u8) {
        <Self as CoreController>::pend_service_call()
    }

    unsafe fn start_first_thread(context: *mut Self::Context) -> ! {
        // Record idle as the current context, then run its body directly
        // on the host stack. With the test harness the idle body reaches
        // the test runner (`idle()` -> `test_main()` -> `test_succeed()`,
        // which exits the process). No actual context switch occurs. The
        // first thread starts with interrupts enabled, as on a core.
        // SAFETY: the caller's contract: the idle thread's context,
        // current from here on.
        unsafe { Self::set_current_thread_context(context) };
        crate::set_interrupts_enabled(true);
        let ctx = unsafe { &*context };
        let main_fn: unsafe extern "C" fn(*mut core::ffi::c_void) =
            unsafe { core::mem::transmute(ctx.main_fn) };
        unsafe {
            main_fn(
                ctx.argument
                    .map_or(core::ptr::null_mut(), |arg| arg.as_ptr().cast()),
            )
        };
        unreachable!("idle thread returned in test harness");
    }

    fn on_abort() -> ! {
        std::process::abort()
    }

    fn on_exit(exit_code: i32) -> ! {
        std::process::exit(exit_code)
    }

    fn on_fault(report: &FaultReport<'_, Self>) -> ! {
        // A kernel fault during a unit test is a test failure: report it
        // and exit with the exit code of the fault's code.
        if let Some(loc) = report.location {
            std::eprintln!("Fault at {}: {}", loc, report.error);
        } else {
            std::eprintln!("Fault: {}", report.error);
        }
        let kernel = report.kernel;
        std::eprintln!("  {:?}", kernel.core_state());
        std::eprintln!("  in {:?}", kernel.context());
        std::eprintln!("  locks held:");
        kernel.held_locks(&mut |lock| std::eprintln!("    {:?}", lock));
        std::eprintln!("  threads:");
        kernel.threads(&mut |thread| std::eprintln!("    {:?}", thread));
        std::process::exit(report.error.code().exit_code());
    }

    #[inline(always)]
    fn on_idle() {}

    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        let rval = unsafe { Self::kernel_syscall_handler(id, arg0, arg1, arg2) };
        // Faithful tail-chain: a syscall that pended a reschedule has it
        // applied before control returns to the caller (as PendSV
        // tail-chains on hardware), unless the test opted into manual
        // pumping to observe the intermediate state.
        if !hal().manual_pump.load(Ordering::SeqCst) {
            crate::drain_service_calls();
        }
        rval
    }

    fn current_thread_context() -> *const Self::Context {
        hal().current_context.load(Ordering::SeqCst)
    }

    unsafe fn set_current_thread_context(context: *const Self::Context) {
        hal()
            .current_context
            .store(context as *mut _, Ordering::SeqCst);
        crate::record_switch(context);
    }

    fn pend_service_call() {
        hal().service_pending.store(true, Ordering::SeqCst);
    }

    fn clear_service_call() {
        hal().service_pending.store(false, Ordering::SeqCst);
    }
}
