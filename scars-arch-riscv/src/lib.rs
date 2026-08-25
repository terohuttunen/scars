#![no_std]
use bit_field::BitField;
use const_env::from_env;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicPtr, Ordering};
use scars_fault::{Fault, FaultContext, FaultContextNode, FaultInfo};
use scars_khal::*;

global_asm!(include_str!("trap.S"));

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct RISCVTrapFrame {
    // Offset Register ABI-Name Description                         Saver
    // --     x0       zero     Hard-wired zero                     --
    //          x0 is not saved in the context
    // 0      x1       ra       Return address                      Caller
    // 1      x2       sp       Stack pointer                       Callee
    // --     x3       gp       Global pointer                      --
    // --     x4       tp       Thread pointer                      --
    //         x3 and x4 are not saved in the context
    // 2-4    x5-7     t0-2     Temporaries                         Caller
    // 5      x8       s0/fp    Saved register/frame pointer        Callee
    // 6      x9       s1       Saved register                      Callee
    // 7-8    x10-11   a0-1     Function arguments/return values    Caller
    // 9-14   x12-17   a2-7     Function arguments                  Caller
    // 15-24  x18-27   s2-11    Saved registers                     Callee
    // 25-28  x28-31   t3-6     Temporaries                         Caller
    gp_regs: [usize; 29],
    pub pc: usize,      // Offset 29
    pub mstatus: usize, // Offset 30
    pub interrupt_threshold: usize,
    // f0-7     ft0-7    FP temporaries
    // f8-9     fs0-1    FP saved registers
    // f10-11   fa0-1    FP arguments/return values
    // f12-17   fa2-7    FP arguments
    // f18-27   fs2-11   FP saved registers
    // f28-31   ft8-11   FP temporaries
    //pub fpu_regs: [usize; 32], // 32..63
}

impl ContextInfo for RISCVTrapFrame {
    fn stack_top_ptr(&self) -> *const u8 {
        self.gp_regs[1] as *const u8
    }

    unsafe fn init(
        _name: &'static str,
        main_fn: *const (),
        argument: Option<*const u8>,
        stack_ptr: *const u8,
        _stack_size: usize,
        context: *mut Self,
    ) {
        let mut mstatus: usize = 0;
        // Set machine previous interrupt enable to enable user mode interrupts
        // when entering the user mode thread.
        mstatus.set_bit(7, true);
        // Set machine previous privilege bits to stay in machine mode
        mstatus.set_bits(11..13, riscv::register::mstatus::MPP::Machine as usize);
        unsafe {
            (*context).gp_regs = [0; 29];
            (*context).gp_regs[0] = on_abort as usize;
            (*context).gp_regs[1] = stack_ptr as usize;
            (*context).gp_regs[7] = argument.map(|a| a as usize).unwrap_or(0);
            (*context).pc = main_fn as usize;
            (*context).mstatus = mstatus;
            (*context).interrupt_threshold = 0;
        }
    }
}

#[unsafe(no_mangle)]
// 'a not 'static because we might have context in stack from nested interrupt
extern "C" fn kernel_trap_handler<'a>(mepc: usize, mtval: usize, mcause: usize) {
    let is_async: bool = (mcause >> 31) & 1 == 1;
    let exception_code: usize = mcause & ((1 << 30) - 1);
    if is_async {
        // Interrupt
        match exception_code {
            // Machine software interrupt - used for service calls
            3 => {
                // Clear the software interrupt first
                RISCV32::clear_service_call();
                // SAFETY: Called from interrupt handler with interrupts disabled
                unsafe {
                    use scars_khal::callbacks::KernelCallbacks;
                    RISCV32::kernel_service_call_handler();
                }
            }
            // Machine timer interrupt
            // SAFETY: Called from interrupt handler with interrupts disabled
            7 => unsafe { RISCV32::kernel_wakeup_handler() },
            // Machine external interrupt
            // SAFETY: Called from interrupt handler with interrupts disabled
            11 => unsafe { RISCV32::kernel_interrupt_handler() },
            _ => RISCV32::on_exit(1),
        }
    } else {
        // Exception
        match exception_code {
            // Environment call from U|S|M-mode
            8 | 9 | 11 => {
                let context = unsafe { &mut *CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst) };
                context.pc = mepc + 4;
                // SAFETY: Called from interrupt handler with interrupts disabled
                let rval = unsafe {
                    RISCV32::kernel_syscall_handler(
                        context.gp_regs[14], // a7
                        context.gp_regs[7],  // a0
                        context.gp_regs[8],  // a1
                        context.gp_regs[9],  // a2
                    )
                };
                // The syscall stub reads the return value from a0.
                context.gp_regs[7] = rval;
            }
            code => {
                let kind = FaultKind::try_from(code).unwrap_or(FaultKind::Unknown);
                let context = unsafe { &mut *CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst) };
                let exception = RISCFault::new(kind, mtval, context);
                RISCV32::kernel_exception_handler(&exception);
            }
        }
    };
}

#[derive(PartialEq, Eq, Copy, Clone, Debug, defmt::Format)]
pub enum FaultKind {
    InstructionAddressMisaligned = 0,
    InstructionAddressFault = 1,
    IllegalInstruction = 2,
    Breakpoint = 3,
    LoadAddressMisaligned = 4,
    LoadAccessFault = 5,
    StoreAddressMisaligned = 6,
    StoreAccessFault = 7,
    // EnvironmentCallFromUMode = 8,
    // EnvironmentCallFromSMode = 9,
    // Reserved = 10,
    // EnvironmentCallFromMMode = 11,
    //InstructionPageFault = 12,
    //LoadPageFault = 13,
    // Reserved2 = 14,
    //StorePageFault = 15,
    Unknown = 255,
}

impl TryFrom<usize> for FaultKind {
    type Error = ();
    fn try_from(value: usize) -> Result<FaultKind, ()> {
        match value {
            0 => Ok(FaultKind::InstructionAddressMisaligned),
            1 => Ok(FaultKind::InstructionAddressFault),
            2 => Ok(FaultKind::IllegalInstruction),
            3 => Ok(FaultKind::Breakpoint),
            4 => Ok(FaultKind::LoadAddressMisaligned),
            5 => Ok(FaultKind::LoadAccessFault),
            6 => Ok(FaultKind::StoreAddressMisaligned),
            7 => Ok(FaultKind::StoreAccessFault),
            _ => Err(()),
        }
    }
}

#[derive(PartialEq, Eq, Copy, Clone, Fault)]
#[fault("RISCV fault: {kind:?} mtval = {mtval}")]
pub struct RISCFault {
    kind: FaultKind,
    mtval: usize,
    frame: *const RISCVTrapFrame,
}

impl RISCFault {
    pub fn new(kind: FaultKind, mtval: usize, frame: &RISCVTrapFrame) -> RISCFault {
        RISCFault {
            kind,
            mtval,
            frame: frame as *const RISCVTrapFrame,
        }
    }
}

#[derive(FaultContext)]
#[fault("riscv frame at {frame:?}")]
pub struct RiscvContext {
    pub frame: *const RISCVTrapFrame,
}

unsafe extern "C" {
    unsafe fn _start_first_thread(idle_context: *mut ()) -> !;
}

/// Absolute address of the CLINT `msip` register, which the service
/// call is raised through. Chip-specific in both base and offset — the
/// E310x CLINT places `msip` at its base, the ESP32-C6 at base +
/// 0x1800 — so every RISC-V board supplies it from the `[env]` block
/// of its manifest.
#[from_env]
const MSIP_ADDR: usize = 0;

const _: () = assert!(
    MSIP_ADDR != 0,
    "RISC-V boards must set MSIP_ADDR in the board manifest's [env] block"
);

#[inline(always)]
fn msip() -> *mut u32 {
    MSIP_ADDR as *mut u32
}

pub struct RISCV32 {}

fn on_abort() -> ! {
    #[cfg(feature = "semihosting")]
    semihosting::process::abort();

    #[cfg(not(feature = "semihosting"))]
    on_exit(1)
}

fn on_exit(_exit_code: i32) -> ! {
    #[cfg(feature = "semihosting")]
    semihosting::process::exit(_exit_code);

    // Abort by disabling interrupts and then waiting for an interrupt
    #[cfg(not(feature = "semihosting"))]
    unsafe {
        riscv::interrupt::disable();
        loop {
            riscv::asm::wfi();
        }
    }
}

fn on_fault(info: &FaultInfo) -> ! {
    let plat = RiscvContext {
        frame: CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst) as *const _,
    };
    let plat_node = FaultContextNode {
        frame: &plat,
        next: info.context,
    };
    let info = info.with_context(&plat_node);

    if let Some(loc) = info.location {
        defmt::error!("Fault at {}:{}: {}", loc.file(), loc.line(), info.error);
    } else {
        defmt::error!("Fault: {}", info.error);
    }
    for (i, frame) in info.context_iter().enumerate() {
        defmt::error!("  {}: {}", i + 1, frame);
    }
    on_exit(1)
}

#[unsafe(no_mangle)]
static CURRENT_THREAD_CONTEXT: AtomicPtr<RISCVTrapFrame> = AtomicPtr::new(core::ptr::null_mut());

impl CoreController for RISCV32 {
    type StackAlignment = A16;
    type Context = RISCVTrapFrame;
    type HardwareError = RISCFault;

    const NUM_CORES: usize = 1;

    #[inline(always)]
    fn current_core_id() -> u8 {
        0
    }

    #[inline(always)]
    fn pend_service_call_on(_core: u8) {
        Self::pend_service_call()
    }

    fn start_first_thread(idle_context: *mut Self::Context) -> ! {
        unsafe { _start_first_thread(idle_context as *mut _) }
    }

    #[inline(always)]
    fn on_abort() -> ! {
        crate::on_abort()
    }

    #[inline(always)]
    fn on_exit(exit_code: i32) -> ! {
        crate::on_exit(exit_code)
    }

    #[inline(always)]
    fn on_fault(info: &FaultInfo) -> ! {
        crate::on_fault(info)
    }

    fn on_breakpoint() {
        unsafe { riscv::asm::ebreak() };
    }

    #[inline(always)]
    fn on_idle() {
        unsafe { riscv::asm::wfi() };
    }

    fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        let rval: usize;
        unsafe {
            asm!(
                "ecall",
                in("a7") id,
                inout("a0") arg0 => rval,
                in("a1") arg1,
                in("a2") arg2,
                options(nostack)
            );
        }
        rval
    }

    fn current_thread_context() -> *const Self::Context {
        unsafe { &*CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst) }
    }

    fn set_current_thread_context(context: *const Self::Context) {
        CURRENT_THREAD_CONTEXT.store(context as *mut _, Ordering::SeqCst);
    }

    fn pend_service_call() {
        unsafe {
            // Enable machine software interrupt if not already enabled
            riscv::register::mie::set_msoft();
            // Trigger the software interrupt
            msip().write_volatile(1);
        }
    }

    fn clear_service_call() {
        unsafe {
            msip().write_volatile(0);
        }
    }
}
