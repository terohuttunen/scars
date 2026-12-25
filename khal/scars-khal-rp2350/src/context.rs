//! Per-core current-thread-context slot, [`CoreController`] impl, the
//! three system exception trampolines that read the slot inline, and the
//! fault vectors.
//!
//! Single-core Cortex-M KHALs let `impl_core_controller!` in
//! `scars-arch-cortex-m` emit SVCall/PendSV/DefaultHandler with a
//! `ldr =SLOT; ldr [...]` prologue. RP2350 has two cores, so the
//! prologue is a CPUID load + array index — handled here with the
//! load baked directly into the naked asm (`sym CURRENT_THREAD_CONTEXT`
//! resolves to the static below). No function-call indirection per
//! exception.

use core::sync::atomic::{AtomicPtr, Ordering};

use scars_arch_cortex_m::{Context as CortexMContext, CortexMFault};
use scars_khal::CoreController;

use crate::{RP2350, global_lock, ipi, multicore, sio_cpuid};

/// Per-core current-thread-context slots. Indexed by `sio_cpuid()`.
/// Read inline by the per-core asm trampolines below (they bake the
/// CPUID load + array index right into the naked asm) and by the
/// [`CoreController::current_thread_context`] trait method. Written
/// only by [`CoreController::set_current_thread_context`].
#[unsafe(no_mangle)]
pub(crate) static CURRENT_THREAD_CONTEXT: [AtomicPtr<CortexMContext>; 2] = [
    AtomicPtr::new(core::ptr::null_mut()),
    AtomicPtr::new(core::ptr::null_mut()),
];

impl CoreController for RP2350 {
    type StackMemory<const SIZE: usize> = scars_arch_cortex_m::StackMemory<SIZE>;
    const MIN_STACK_SIZE: usize = scars_arch_cortex_m::MIN_STACK_SIZE;
    /// A stack limit in each core's `PSPLIM`.
    const STACK_GUARD_SIZE: Option<usize> = scars_arch_cortex_m::STACK_GUARD_SIZE;
    type Context = CortexMContext;
    type HardwareError = CortexMFault;
    /// PendSV runs at the lowest hardware priority, the level of
    /// interrupt priority 0.
    const SERVICE_CALL_PRIORITY: Option<u8> = Some(0);

    /// RP2350 ships with two Cortex-M33 cores. Both run the SCARS
    /// kernel under their own per-core scheduler; cross-core ops
    /// are dispatched via [`pend_service_call_on`] + the SIO doorbell.
    const NUM_CORES: usize = 2;

    #[inline(always)]
    fn current_core_id() -> u8 {
        sio_cpuid()
    }

    #[inline(always)]
    fn pend_service_call_on(core: u8) {
        if core == sio_cpuid() {
            scars_arch_cortex_m::pend_service_call()
        } else {
            ipi::ring();
        }
    }

    unsafe fn acquire_global_lock() {
        // SAFETY: the caller's contract.
        unsafe { global_lock::acquire() }
    }

    unsafe fn try_acquire_global_lock() -> bool {
        // SAFETY: the caller's contract.
        unsafe { global_lock::try_acquire() }
    }

    unsafe fn release_global_lock() {
        // SAFETY: the caller's contract.
        unsafe { global_lock::release() }
    }

    #[inline(always)]
    unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
        // Populate this core's context slot before the arch asm hands
        // off; any exception fired after `start_first_thread` will
        // read the slot through the inline CPUID + array load baked
        // into the trampolines below.
        // SAFETY: the caller's contract: the idle thread's context,
        // current from here on.
        unsafe { <Self as CoreController>::set_current_thread_context(idle_context) };

        // On core 1, this is the last hook the kernel gives us
        // before `start_first_thread`'s asm switches to the idle
        // thread and never returns. By this point
        // `Scheduler::start_on(1)` has already published
        // `SCHEDULERS[1]` and set `SCHEDULER_INITIALIZED[1]`, so it
        // is now safe for core 0 to dispatch cross-core ops to us.
        // Tell core 0 (which is busy-polling in `launch_core1`) that
        // we're ready.
        if sio_cpuid() == 1 {
            multicore::signal_core1_alive();
        }

        scars_arch_cortex_m::enable_fault_exceptions();
        unsafe extern "C" {
            /// The low ends of core 0's and core 1's main stacks, the
            /// guards' included; see `default.lds`.
            static _stack_end: u8;
            static _core1_stack_bottom: u8;
        }
        let main_stack_low = if sio_cpuid() == 0 {
            &raw const _stack_end
        } else {
            &raw const _core1_stack_bottom
        };
        // SAFETY: the caller's contract. `default.lds` aligns each core's
        // low end to 8 bytes and reserves the guard above it, and the
        // core's MSP lies in its own region, above the guard.
        unsafe { scars_arch_cortex_m::start_first_thread(idle_context, main_stack_low as usize) }
    }

    /// On core 1, exits with code 134 through core 0; see `on_exit`.
    #[inline(always)]
    fn on_abort() -> ! {
        if sio_cpuid() != 0 {
            ipi::exit_through_core0(134)
        }
        scars_arch_cortex_m::on_abort()
    }

    /// The debugger services the semihosting of core 0 alone: core 1
    /// hands its exit to core 0 and parks.
    #[inline(always)]
    fn on_exit(exit_code: i32) -> ! {
        if sio_cpuid() != 0 {
            ipi::exit_through_core0(exit_code)
        }
        scars_arch_cortex_m::on_exit(exit_code)
    }

    /// On core 1, reports the fault and exits with the exit code of the
    /// fault's code through core 0; see `on_exit`.
    #[inline(always)]
    fn on_fault(report: &scars_khal::FaultReport<'_, Self>) -> ! {
        if sio_cpuid() != 0 {
            scars_arch_cortex_m::report_fault(report);
            ipi::exit_through_core0(report.error.code().exit_code())
        }
        scars_arch_cortex_m::on_fault(report)
    }

    #[inline(always)]
    fn on_idle() {
        scars_arch_cortex_m::on_idle()
    }

    #[inline(always)]
    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        // SAFETY: the caller's contract.
        unsafe { scars_arch_cortex_m::syscall(id, arg0, arg1, arg2) }
    }

    #[inline(always)]
    fn current_thread_context() -> *const Self::Context {
        CURRENT_THREAD_CONTEXT[sio_cpuid() as usize].load(Ordering::Relaxed) as *const _
    }

    #[inline(always)]
    unsafe fn set_current_thread_context(context: *const Self::Context) {
        CURRENT_THREAD_CONTEXT[sio_cpuid() as usize].store(context as *mut _, Ordering::Relaxed);
    }

    #[inline(always)]
    fn pend_service_call() {
        scars_arch_cortex_m::pend_service_call()
    }

    #[inline(always)]
    fn clear_service_call() {
        scars_arch_cortex_m::clear_service_call()
    }
}

// ── System exception trampolines (multi-core variant) ─────────────────
//
// These three handlers (SVCall, PendSV, DefaultHandler) are normally
// supplied by `scars_arch_cortex_m::impl_core_controller!` for
// single-core KHALs, but RP2350 needs the slot load to read the
// per-core `CURRENT_THREAD_CONTEXT[cpuid]` array.

/// SVCall handler. Calls `_kernel_syscall_handler` with the syscall id
/// and args the SVC site passed in r0-r3, read from the caller's
/// exception frame on PSP: SVCall tail-chains from an exception taken
/// ahead of it with r0-r3 as that handler left them, and the frame
/// holds the caller's. The caller is a thread, on PSP.
#[unsafe(naked)]
#[unsafe(export_name = "SVCall")]
#[unsafe(link_section = ".SVCall.user")]
pub unsafe extern "C" fn _scars_rp2350_svcall() {
    core::arch::naked_asm!(
        "push   {{r4, r5, r6, lr}}",        // r6 alignment padding
        // r4 = old Context* = CURRENT_THREAD_CONTEXT[CPUID].load()
        "ldr    r5, =0xd0000000",           // SIO->CPUID
        "ldr    r4, [r5]",                  // r4 = cpuid (0 or 1)
        "ldr    r5, ={array}",              // r5 = &CURRENT_THREAD_CONTEXT
        "ldr    r4, [r5, r4, lsl #2]",      // r4 = ARRAY[cpuid] (AtomicPtr value)
        "mrs    r3, psp",
        "ldm    r3, {{r0-r3}}",             // frame's r0-r3; base in list, no writeback
        "bl     _kernel_syscall_handler",
        "mrs    r1, psp",
        "str    r0, [r1]",                  // write return value to PSP[0]
        // r1 = new Context* (re-read; kernel handler may have updated it)
        "ldr    r5, =0xd0000000",
        "ldr    r1, [r5]",
        "ldr    r5, ={array}",
        "ldr    r1, [r5, r1, lsl #2]",
        "mov    r0, r4",                    // r0 = old Context*
        "pop    {{r4, r5, r6, lr}}",
        "b      _switch_context",
        array = sym CURRENT_THREAD_CONTEXT,
    );
}

/// PendSV handler. Same multi-core slot-load shape as SVCall, minus
/// the syscall return-value write.
#[unsafe(naked)]
#[unsafe(export_name = "PendSV")]
#[unsafe(link_section = ".PendSV.user")]
pub unsafe extern "C" fn _scars_rp2350_pendsv() {
    core::arch::naked_asm!(
        "push   {{r4, r5, r6, lr}}",
        "ldr    r5, =0xd0000000",
        "ldr    r4, [r5]",
        "ldr    r5, ={array}",
        "ldr    r4, [r5, r4, lsl #2]",      // r4 = old Context*
        "bl     _kernel_service_call_handler",
        "ldr    r5, =0xd0000000",
        "ldr    r1, [r5]",
        "ldr    r5, ={array}",
        "ldr    r1, [r5, r1, lsl #2]",      // r1 = new Context*
        "mov    r0, r4",
        "pop    {{r4, r5, r6, lr}}",
        "b      _switch_context",
        array = sym CURRENT_THREAD_CONTEXT,
    );
}

/// DefaultHandler. No context switch needed — just preserve lr
/// (EXC_RETURN) across the kernel handler call.
#[unsafe(naked)]
#[unsafe(export_name = "DefaultHandler")]
#[unsafe(link_section = ".DefaultHandler.user")]
pub unsafe extern "C" fn _scars_rp2350_default_handler() {
    core::arch::naked_asm!(
        "push   {{r4, lr}}", // r4 alignment padding
        "bl     _kernel_interrupt_handler",
        "pop    {{r4, lr}}",
        "bx     lr",
    );
}

/// The body of a fault vector of this khal: `fault_vector!` with the top
/// of the calling core's main stack, `_stack_start` on core 0 and
/// `_core1_stack_top` on core 1, selected by SIO CPUID.
macro_rules! fault_vector {
    () => {
        scars_arch_cortex_m::fault_vector!(
            scars_arch_cortex_m::fault_exception::<RP2350>,
            stack_top = "ldr r3, =0xd0000000", // SIO->CPUID
            "ldr r3, [r3]",
            "ldr r2, =_stack_start",
            "cmp r3, #0",
            "it ne",
            "ldrne r2, =_core1_stack_top",
        )
    };
}

/// HardFault vector: passes the exception frame and EXC_RETURN to
/// `fault_exception`, which reports the fault through the kernel's
/// hardware exception path.
#[unsafe(export_name = "HardFault")]
#[unsafe(link_section = ".HardFault.user")]
#[unsafe(naked)]
pub unsafe extern "C" fn _scars_rp2350_hard_fault() -> ! {
    fault_vector!()
}

/// MemManage vector: as `_scars_rp2350_hard_fault`.
#[unsafe(export_name = "MemoryManagement")]
#[unsafe(naked)]
pub unsafe extern "C" fn _scars_rp2350_mem_manage_fault() -> ! {
    fault_vector!()
}

/// BusFault vector: as `_scars_rp2350_hard_fault`.
#[unsafe(export_name = "BusFault")]
#[unsafe(naked)]
pub unsafe extern "C" fn _scars_rp2350_bus_fault() -> ! {
    fault_vector!()
}

/// UsageFault vector: as `_scars_rp2350_hard_fault`.
#[unsafe(export_name = "UsageFault")]
#[unsafe(naked)]
pub unsafe extern "C" fn _scars_rp2350_usage_fault() -> ! {
    fault_vector!()
}
