#![no_std]
pub mod nvic;

use core::arch::{asm, naked_asm};
use core::sync::atomic::AtomicPtr;
use cortex_m_rt::exception;
use scars_fault::*;
use scars_khal::*;

#[unsafe(no_mangle)]
pub static CURRENT_THREAD_CONTEXT: AtomicPtr<Context> = AtomicPtr::new(core::ptr::null_mut());

/// Bytes `Context::init` writes below a thread's stack top: the basic
/// exception frame the thread's first exception return pops.
pub const MIN_STACK_SIZE: usize = core::mem::size_of::<cortex_m_rt::ExceptionFrame>();

/// The memory of a thread stack of a khal on this crate, its
/// `CoreController::StackMemory`: `SIZE` bytes aligned to 8, the
/// alignment of the AAPCS and of exception entry.
#[repr(C, align(8))]
pub struct StackMemory<const SIZE: usize>([u8; SIZE]);

/// ARMv6-M thread context. Smaller than the ARMv7-M cousin — no FPU
/// register slots, and the per-thread interrupt-mask state is just
/// the saved PRIMASK bit (M0 has no BASEPRI; PRIMASK is the whole
/// masking state).
///
/// Layout is referenced by offset from the inline asm below:
/// r4..r11 at 0..32, lr at 32, sp at 36, primask at 40.
#[repr(C)]
#[derive(Debug)]
pub struct Context {
    r4: u32,
    r5: u32,
    r6: u32,
    r7: u32,
    r8: u32,
    r9: u32,
    r10: u32,
    r11: u32,
    lr: u32,
    sp: u32,
    primask: u32,
}

impl ContextInfo for Context {
    fn stack_top_ptr(&self) -> *const u8 {
        self.sp as *const _
    }

    /// The return address in the exception frame at `sp`, which the
    /// exception that switched the thread out stacked, or `init` built.
    unsafe fn saved_pc(&self) -> Option<usize> {
        // SAFETY: the caller's contract: a switched-out thread's `sp` points
        // at its exception frame, whose seventh word is the return address.
        Some(unsafe { (self.sp as *const u32).add(6).read() } as usize)
    }

    unsafe fn init(
        _name: &'static str,
        main_fn: *const (),
        argument: Option<*const u8>,
        stack_ptr: *const u8,
        _stack_size: usize,
        context: *mut Self,
    ) {
        unsafe {
            (*context).r4 = 0;
            (*context).r5 = 0;
            (*context).r6 = 0;
            (*context).r7 = 0;
            (*context).r8 = 0;
            (*context).r9 = 0;
            (*context).r10 = 0;
            (*context).r11 = 0;
            // EXC_RETURN cookie: thread mode, PSP, basic frame, no FP
            // (bit 4 set ⇒ no FP frame; ARMv6-M has no FPU so always
            // basic). Same encoding as on M3.
            (*context).lr = 0xFFFFFFFD;

            // Allocate a basic exception frame at the top of the
            // thread stack; the CPU will pop it on the first
            // exception-return into this thread.
            let frame_ptr = stack_ptr.sub(core::mem::size_of::<cortex_m_rt::ExceptionFrame>())
                as *mut cortex_m_rt::ExceptionFrame;
            (*context).sp = frame_ptr as u32;
            // A thread starts with interrupts enabled (PRIMASK 0): it
            // holds no ceiling and no interrupt lock, whatever its
            // builder holds.
            (*context).primask = 0;

            (*frame_ptr).set_r0(argument.unwrap_or(core::ptr::null()) as u32);
            (*frame_ptr).set_r1(0);
            (*frame_ptr).set_r2(0);
            (*frame_ptr).set_r3(0);
            (*frame_ptr).set_r12(0);
            (*frame_ptr).set_lr(on_abort as *const () as u32);
            (*frame_ptr).set_pc(main_fn as u32);
            (*frame_ptr).set_xpsr(0x01000000);
        }
    }
}

#[repr(C)]
#[derive(PartialEq, Eq, Copy, Clone, Debug, defmt::Format)]
pub enum FaultKind {
    HardFault = 3,
}

/// The registers the core stacks on exception entry, in stacking order.
#[repr(C)]
#[derive(PartialEq, Eq, Copy, Clone, Debug, defmt::Format)]
pub struct ExceptionFrame {
    pub r0: u32,
    pub r1: u32,
    pub r2: u32,
    pub r3: u32,
    pub r12: u32,
    pub lr: u32,
    /// The address of the instruction the exception interrupted: the
    /// faulting instruction, for a synchronous fault.
    pub pc: u32,
    pub xpsr: u32,
}

/// A HardFault, with the registers the core stacked. ARMv6-M latches no
/// fault status.
#[derive(PartialEq, Eq, Copy, Clone, Fault)]
#[fault(domain = scars_fault::domain::CORTEX_M_EXCEPTION)]
#[fault("Cortex-M0 {kind:?}")]
pub struct CortexMFault {
    /// The exception the core took.
    #[fault(number)]
    pub kind: FaultKind,
    /// The registers the core stacked.
    pub frame: ExceptionFrame,
    /// The EXC_RETURN value of the exception entry. Bit 2 set: the core
    /// stacked the frame on the process stack, in a thread; clear: on the
    /// main stack, in a handler or before the first thread.
    pub exc_return: u32,
}

impl CortexMFault {
    /// Writes the fault's registers through defmt.
    pub fn report(&self) {
        let stack = if self.exc_return & (1 << 2) != 0 {
            "process stack"
        } else {
            "main stack"
        };
        let frame = &self.frame;
        defmt::error!(
            "  {} at pc {=u32:#010x}, lr {=u32:#010x}, xpsr {=u32:#010x}, from the {=str}",
            self.kind,
            frame.pc,
            frame.lr,
            frame.xpsr,
            stack
        );
        defmt::error!(
            "  r0 {=u32:#010x} r1 {=u32:#010x} r2 {=u32:#010x} r3 {=u32:#010x} r12 {=u32:#010x}",
            frame.r0,
            frame.r1,
            frame.r2,
            frame.r3,
            frame.r12
        );
    }
}

/// Report the HardFault the core is taking through the kernel's hardware
/// exception path, with the registers stacked at `frame`. Entered from
/// the HardFault vector of `H` alone, which passes the stack pointer and
/// the EXC_RETURN value of the exception entry.
///
/// # Safety
/// `frame` is the stack pointer the exception entry stacked its frame at,
/// and `exc_return` the EXC_RETURN value of that entry.
pub unsafe extern "C" fn fault_exception<H>(frame: *const ExceptionFrame, exc_return: u32) -> !
where
    H: CoreController<Context = Context, HardwareError = CortexMFault>,
{
    use scars_khal::callbacks::KernelCallbacks;
    let fault = CortexMFault {
        kind: FaultKind::HardFault,
        // SAFETY: the caller's contract.
        frame: unsafe { frame.read() },
        exc_return,
    };
    // SAFETY: `H`'s vector is linked into the kernel built with `H` as its
    // khal, whose `HardwareError` is `CortexMFault`.
    unsafe { H::kernel_exception_handler(&fault) }
}

/// # Safety
/// As `CoreController::start_first_thread`.
pub unsafe fn start_first_thread(idle_context: *mut Context) -> ! {
    unsafe {
        CURRENT_THREAD_CONTEXT.store(idle_context, core::sync::atomic::Ordering::SeqCst);
        asm!(
            // r0 = idle_context on entry; preserve it in r6 since the
            // exception-frame pop below clobbers r0–r3.
            "mov    r6, r0",

            // r4 = context.sp = prebuilt exception frame
            "ldr    r4, [r6, #9*4]",

            // r5 = frame.pc (idle main_fn)
            "ldr    r5, [r4, #6*4]",

            // LR = frame.lr, `on_abort` by `Context::init`, which a
            // thread body that returns branches to. ARMv6-M loads no
            // high register directly; r2 holds the value until the pop
            // reloads it.
            "ldr    r2, [r4, #5*4]",
            "mov    lr, r2",

            // Pop r0–r3 from the frame so the thread sees its argument
            // in r0 on entry. (No ldmia with high registers on ARMv6-M.)
            "ldr    r0, [r4, #0]",
            "ldr    r1, [r4, #4]",
            "ldr    r2, [r4, #8]",
            "ldr    r3, [r4, #12]",

            // Discard the rest of the frame (r12, pc, xpsr) by
            // advancing PSP past the whole frame.
            "adds   r4, r4, #8*4",
            "msr    psp, r4",
            "isb",

            // Switch to PSP, thread mode.
            "movs   r4, #2",
            "msr    control, r4",
            "isb",

            // Restore the thread's saved PRIMASK.
            "ldr    r2, [r6, #10*4]",
            "msr    primask, r2",

            // Jump to thread main.
            "bx     r5",
            in("r0") idle_context,
            options(noreturn)
        )
    }
}

pub fn on_abort() -> ! {
    #[cfg(feature = "semihosting")]
    semihosting::process::abort();

    #[cfg(not(feature = "semihosting"))]
    on_exit(1)
}

pub fn on_exit(exit_code: i32) -> ! {
    #[cfg(feature = "semihosting")]
    semihosting::process::exit(exit_code);

    #[cfg(not(feature = "semihosting"))]
    loop {
        cortex_m::asm::wfi();
    }
}

/// Print `report` through defmt, with a HardFault's registers, then end
/// the run with the exit code of the fault's code.
pub fn on_fault<H: CoreController<HardwareError = CortexMFault>>(report: &FaultReport<'_, H>) -> ! {
    scars_khal::fault::report(report);
    if let Some(fault) = report.hardware {
        fault.report();
    }
    on_exit(report.error.code().exit_code())
}

pub fn on_idle() {
    cortex_m::asm::wfi();
}

/// See `scars_arch_cortex_m::on_idle_active`. STM32F0 (Cortex-M0)
/// will likely run into the same probe-rs-RTT streaming issue as F1
/// when wfi sleeps the core; KHAL can opt into this if needed.
pub fn on_idle_active() {
    cortex_m::asm::nop();
}

/// # Safety
/// As `CoreController::syscall`.
pub unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
    let rval: usize;
    unsafe {
        asm!(
            "svc #0",
            inout("r0") id => rval,
            in("r1") arg0,
            in("r2") arg1,
            in("r3") arg2,
            options(nostack)
        );
    }
    rval
}

/// Pend PendSV, the service call. Any context. The ICSR write carries
/// `PENDSVSET` alone: a write of 1 to both `PENDSVSET` and `PENDSVCLR`
/// is UNPREDICTABLE.
pub fn pend_service_call() {
    cortex_m::peripheral::SCB::set_pendsv();
}

/// Remove PendSV's pending state. Any context. The ICSR write carries
/// `PENDSVCLR` alone; see `pend_service_call`.
pub fn clear_service_call() {
    cortex_m::peripheral::SCB::clear_pendsv();
}

/// Pin every kernel-owned exception (SVCall, PendSV) to the lowest
/// NVIC priority. The kernel-priority-is-lowest invariant is a
/// scars-wide assumption; on ARMv6-M with no BASEPRI it's also
/// load-bearing — see `nvic::Nvic::set_threshold`.
pub fn init_kernel_priorities(scb: &mut cortex_m::peripheral::SCB) {
    unsafe {
        scb.set_priority(cortex_m::peripheral::scb::SystemHandler::SVCall, 0xFF);
        scb.set_priority(cortex_m::peripheral::scb::SystemHandler::PendSV, 0xFF);
    }
}

#[macro_export]
macro_rules! impl_core_controller {
    ($struct_name:ident) => {
        $crate::impl_core_controller!($struct_name, on_idle = $crate::on_idle());
    };
    ($struct_name:ident, on_idle = $on_idle:expr) => {
        /// HardFault vector: passes the exception frame and EXC_RETURN to
        /// `fault_exception`, which reports the fault through the kernel's
        /// hardware exception path.
        #[unsafe(export_name = "HardFault")]
        #[unsafe(link_section = ".HardFault.user")]
        #[unsafe(naked)]
        pub unsafe extern "C" fn _scars_hard_fault() -> ! {
            // Entered with LR holding EXC_RETURN, whose bit 2 selects the
            // stack the core stacked the frame on: the process stack when
            // set, the main stack when clear. Nothing is pushed before the
            // branch, so the selected stack pointer is the frame's address.
            // `bl` reaches the entry from anywhere in flash; the entry does
            // not return, so the LR it writes is unused.
            ::core::arch::naked_asm!(
                "movs r0, #4",
                "mov r1, lr",
                "tst r0, r1",
                "beq 1f",
                "mrs r0, psp",
                "bl {entry}",
                "1:",
                "mrs r0, msp",
                "bl {entry}",
                entry = sym $crate::fault_exception::<$struct_name>,
            )
        }

        impl ::scars_khal::CoreController for $struct_name {
            type StackMemory<const SIZE: usize> = $crate::StackMemory<SIZE>;
            const MIN_STACK_SIZE: usize = $crate::MIN_STACK_SIZE;
            type Context = $crate::Context;
            type HardwareError = $crate::CortexMFault;
            /// PendSV runs at the lowest hardware priority, the level of
            /// interrupt priority 0.
            const SERVICE_CALL_PRIORITY: Option<u8> = Some(0);

            const NUM_CORES: usize = 1;

            #[inline(always)]
            fn current_core_id() -> u8 {
                0
            }

            #[inline(always)]
            fn pend_service_call_on(_core: u8) {
                $crate::pend_service_call()
            }

            #[inline(always)]
            unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
                // SAFETY: the caller's contract.
                unsafe { $crate::start_first_thread(idle_context) }
            }

            #[inline(always)]
            fn on_abort() -> ! {
                $crate::on_abort()
            }

            #[inline(always)]
            fn on_exit(exit_code: i32) -> ! {
                $crate::on_exit(exit_code)
            }

            #[inline(always)]
            fn on_fault(report: &::scars_khal::FaultReport<'_, Self>) -> ! {
                $crate::on_fault(report)
            }

            #[inline(always)]
            fn on_idle() {
                $on_idle;
            }

            #[inline(always)]
            unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
                // SAFETY: the caller's contract.
                unsafe { $crate::syscall(id, arg0, arg1, arg2) }
            }

            #[inline(always)]
            fn current_thread_context() -> *const Self::Context {
                CURRENT_THREAD_CONTEXT.load(core::sync::atomic::Ordering::Relaxed)
            }

            #[inline(always)]
            unsafe fn set_current_thread_context(context: *const Self::Context) {
                CURRENT_THREAD_CONTEXT
                    .store(context as *mut _, core::sync::atomic::Ordering::Relaxed);
            }

            #[inline(always)]
            fn pend_service_call() {
                $crate::pend_service_call()
            }

            #[inline(always)]
            fn clear_service_call() {
                $crate::clear_service_call()
            }
        }
    };
}

/// SVC exception handler — ARMv6-M version. Calls
/// `_kernel_syscall_handler(id, arg0, arg1, arg2)` with the r0–r3 of
/// the SVC site, read from the caller's exception frame on PSP, and on
/// return tail-jumps to `_switch_context` with r0 = OLD context, r1 =
/// NEW context.
///
/// SVCall runs at the lowest priority, so an interrupt that becomes
/// pending while SVCall is entered is taken first, and SVCall
/// tail-chains from it with r0–r3 as that handler left them. The frame
/// holds the caller's. The caller is a thread, on PSP.
#[unsafe(naked)]
#[unsafe(export_name = "SVCall")]
#[unsafe(link_section = ".SVCall.user")]
pub unsafe extern "C" fn svcall() {
    naked_asm!(
        // Stack the OLD context pointer and the EXC_RETURN cookie:
        //   SP[0] = OLD context, SP[4] = lr_saved.
        "push   {{r0, lr}}",
        "ldr    r0, ={ctx}",
        "ldr    r0, [r0]",
        "str    r0, [sp]",

        // The syscall id and arguments from the frame's r0–r3 slots.
        // The base `r3` is in the list, so the load writes no base
        // back.
        "mrs    r3, psp",
        "ldm    r3, {{r0-r3}}",
        "bl     _kernel_syscall_handler",
        // r0 = syscall return value; r4–r11 preserved by AAPCS.

        // Write the return value into the SVC exception frame's r0
        // slot so the thread observes it after EXC_RETURN.
        "mrs    r1, psp",
        "str    r0, [r1]",

        // Recover OLD context and EXC_RETURN from the stack.
        "pop    {{r0, r3}}",
        "mov    lr, r3",

        // r1 = currently-installed thread context (may differ from
        // OLD if the syscall switched threads).
        "ldr    r1, ={ctx}",
        "ldr    r1, [r1]",

        "b      _switch_context",
        ctx = sym CURRENT_THREAD_CONTEXT,
    );
}

/// Context-switch primitive. Entered via `b _switch_context` from the
/// tail of an exception handler. r0 = outgoing Context*, r1 = incoming
/// Context*. Returns via `bx lr` which performs the parent exception's
/// EXC_RETURN.
///
/// ARMv6-M caveats that drive the shape:
/// - `stmia`/`ldmia` register lists are limited to {r0–r7} and cannot
///   include `lr`; r8–r11 and lr are moved through low registers.
/// - No IT blocks; the threshold-application branch uses explicit
///   `beq`/`b` instead of conditional execution.
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = "._switch_context.user")]
pub unsafe extern "C" fn _switch_context(_old: *mut Context, _new: *const Context) {
    naked_asm!(
        // Fast path: same context, just return.
        "cmp    r0, r1",
        "beq    9f",
        // --- Save outgoing context (r0 points to outgoing Context) ---
        // r4–r7 first.
        "str    r4, [r0, #0]",
        "str    r5, [r0, #4]",
        "str    r6, [r0, #8]",
        "str    r7, [r0, #12]",
        // r8–r11 via low-register staging.
        "mov    r4, r8",
        "mov    r5, r9",
        "mov    r6, r10",
        "mov    r7, r11",
        "str    r4, [r0, #16]",
        "str    r5, [r0, #20]",
        "str    r6, [r0, #24]",
        "str    r7, [r0, #28]",
        // lr (EXC_RETURN cookie) via r4.
        "mov    r4, lr",
        "str    r4, [r0, #32]",
        // psp into context.sp.
        "mrs    r4, psp",
        "str    r4, [r0, #36]",
        // primask into context.primask.
        "mrs    r4, primask",
        "str    r4, [r0, #40]",
        // --- Restore incoming context (r1 points to incoming Context) ---
        // primask from context.primask.
        "ldr    r4, [r1, #40]",
        "msr    primask, r4",
        // psp from context.sp.
        "ldr    r4, [r1, #36]",
        "msr    psp, r4",
        // r8–r11 first, while we can still use r4–r7 as scratch.
        "ldr    r4, [r1, #16]",
        "mov    r8, r4",
        "ldr    r4, [r1, #20]",
        "mov    r9, r4",
        "ldr    r4, [r1, #24]",
        "mov    r10, r4",
        "ldr    r4, [r1, #28]",
        "mov    r11, r4",
        // lr.
        "ldr    r4, [r1, #32]",
        "mov    lr, r4",
        // r4–r7 last, since we used them as scratch above.
        "ldr    r4, [r1, #0]",
        "ldr    r5, [r1, #4]",
        "ldr    r6, [r1, #8]",
        "ldr    r7, [r1, #12]",
        "dsb",
        "isb",
        "9:",
        "bx     lr",
    );
}

/// Common entry for any IRQ that doesn't have its own dedicated
/// handler. Routes through `_kernel_interrupt_handler` which looks up
/// the per-IRQ closure registered via `InterruptHandler`.
#[unsafe(naked)]
#[unsafe(export_name = "DefaultHandler")]
#[unsafe(link_section = ".DefaultHandler.user")]
pub unsafe extern "C" fn default_handler() {
    naked_asm!(
        // Push lr via low register; ARMv6-M cannot push lr+r0 in one
        // shot.
        "mov    r1, lr",
        "push   {{r0, r1}}",
        "bl     _kernel_interrupt_handler",
        "pop    {{r0, r1}}",
        "mov    lr, r1",
        "bx     lr",
    );
}

#[exception]
unsafe fn SysTick() -> ! {
    loop {}
}

#[exception]
unsafe fn NonMaskableInt() -> ! {
    loop {}
}

/// PendSV handler — kernel service-call / context-switch trampoline.
#[unsafe(naked)]
#[unsafe(export_name = "PendSV")]
#[unsafe(link_section = ".PendSV.user")]
pub unsafe extern "C" fn pendsv() {
    naked_asm!(
        "ldr    r0, ={ctx}",
        "ldr    r0, [r0]",
        "mov    r1, lr",
        "push   {{r0, r1}}",
        "bl     _kernel_service_call_handler",
        "pop    {{r0, r1}}",
        "mov    lr, r1",
        "ldr    r1, ={ctx}",
        "ldr    r1, [r1]",
        "b      _switch_context",
        ctx = sym CURRENT_THREAD_CONTEXT,
    );
}
