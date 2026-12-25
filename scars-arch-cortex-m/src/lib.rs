#![no_std]
pub mod nvic;

use core::arch::{asm, naked_asm};
use cortex_m_rt::exception;
use scars_fault::*;
use scars_khal::*;

/// Bytes `Context::init` writes below a thread's stack top: the basic
/// exception frame the thread's first exception return pops.
pub const MIN_STACK_SIZE: usize = core::mem::size_of::<cortex_m_rt::ExceptionFrame>();

/// How a khal on this crate checks the low end of a thread stack, its
/// `CoreController::STACK_GUARD_SIZE`. ARMv8-M Mainline: a stack limit,
/// `Some(0)`, in `PSPLIM`. ARMv7-M with `mpu-stack-guard`: a guard of
/// [`MPU_GUARD_SIZE`] bytes, one MPU region. Otherwise no check.
#[cfg(target_feature = "v8m.main")]
pub const STACK_GUARD_SIZE: Option<usize> = Some(0);
#[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
pub const STACK_GUARD_SIZE: Option<usize> = Some(MPU_GUARD_SIZE);
#[cfg(not(any(target_feature = "v8m.main", feature = "mpu-stack-guard")))]
pub const STACK_GUARD_SIZE: Option<usize> = None;

/// The memory of a thread stack of a khal on this crate, its
/// `CoreController::StackMemory`: `SIZE` bytes aligned to 8, the
/// alignment of the AAPCS and of exception entry, or with an MPU guard
/// to [`MPU_GUARD_SIZE`], the alignment of the guard's region.
#[repr(C)]
#[cfg_attr(
    all(
        not(target_feature = "v8m.main"),
        feature = "mpu-stack-guard",
        target_feature = "fpregs"
    ),
    repr(align(128))
)]
#[cfg_attr(
    all(
        not(target_feature = "v8m.main"),
        feature = "mpu-stack-guard",
        not(target_feature = "fpregs")
    ),
    repr(align(32))
)]
#[cfg_attr(
    not(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard")),
    repr(align(8))
)]
pub struct StackMemory<const SIZE: usize>([u8; SIZE]);

/// `StackMemory` aligns each thread stack's guard region to its size.
#[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
const _: () = assert!(core::mem::align_of::<StackMemory<0>>() == MPU_GUARD_SIZE);

/// Bytes of the MPU stack guard, one MPU region. An exception frame lies
/// within its size below the stack pointer, from an 8-byte aligned base,
/// and the core writes the frame's basic part at its low end. A guard at
/// least that size holds the low end of every frame that does not fit
/// above it, so the stacking faults and writes nothing below the guard:
/// with a floating-point unit 128 bytes, past the 104 of an extended
/// frame; otherwise 32, a basic frame's and the smallest region of an
/// ARMv7-M MPU.
#[cfg(target_feature = "fpregs")]
pub const MPU_GUARD_SIZE: usize = 128;
#[cfg(not(target_feature = "fpregs"))]
pub const MPU_GUARD_SIZE: usize = 32;

/// Bytes at the low end of each core's main stack that its check
/// reserves, from the `main_stack_low` of [`start_first_thread`] up.
/// ARMv7-M with `mpu-stack-guard`: an MPU region that faults every
/// access outside HardFault and NMI. ARMv8-M Mainline: the bytes below
/// `MSPLIM`, which HardFault and NMI stack into past the limit. A main
/// stack overflow stacks at most two exception frames there, 108 bytes
/// each with floating-point state: the frame of the fault, which faults
/// itself, and the frame of the HardFault it escalates to.
pub const MAIN_STACK_GUARD_SIZE: usize = 256;

/// The stack guards in the MPU, in the calling core's two highest
/// regions, which take priority over every region below them where they
/// overlap: the running thread's guard in the highest, the main stack's
/// guard in the next. Each region denies every access, privileged
/// included, and execution. The MPU runs with `PRIVDEFENA`, the default
/// memory map for privileged accesses outside its regions, and with
/// `HFNMIENA` clear, which runs HardFault and NMI on the default map.
/// `enable` disables every other region: the regions below the guards'
/// are the application's from the first thread on. `_switch_context`
/// leaves `MPU_RNR` as it found it, so a region selected ahead of a
/// switch stays selected; contexts that program the MPU serialize their
/// accesses to RNR and the region registers among themselves.
#[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
mod mpu_guard {
    use super::{MAIN_STACK_GUARD_SIZE, MPU_GUARD_SIZE};
    use cortex_m::peripheral::MPU;

    const RBAR_VALID: u32 = 1 << 4;
    /// RASR of the thread's guard: XN, AP 0b000 for no access, the SIZE
    /// field of a `MPU_GUARD_SIZE` region, `2^(SIZE + 1)` bytes, and
    /// ENABLE.
    const RASR_GUARD: u32 = (1 << 28) | ((MPU_GUARD_SIZE.trailing_zeros() - 1) << 1) | 1;
    /// RASR of the main stack's guard: as `RASR_GUARD`, of a
    /// `MAIN_STACK_GUARD_SIZE` region.
    const RASR_MAIN_GUARD: u32 =
        (1 << 28) | ((MAIN_STACK_GUARD_SIZE.trailing_zeros() - 1) << 1) | 1;
    const CTRL_ENABLE: u32 = 1 << 0;
    const CTRL_PRIVDEFENA: u32 = 1 << 2;

    /// The number of regions of the calling core's MPU, 0 without one.
    fn regions() -> u32 {
        // SAFETY: `MPU::PTR` is the MPU's fixed address, and a read of
        // its TYPE register has no side effect.
        (unsafe { (*MPU::PTR)._type.read() } >> 8) & 0xFF
    }

    /// The RBAR word that places the guard region at `base`, aligned to
    /// `MPU_GUARD_SIZE`. Its VALID bit selects the region by the word's
    /// REGION field, which a write of the word to RBAR copies into RNR.
    /// Panics on a core without an MPU region.
    pub fn rbar(base: usize) -> u32 {
        let region = regions()
            .checked_sub(1)
            .expect("MPU stack guard on a core without an MPU");
        base as u32 | RBAR_VALID | region
    }

    /// Disable the calling core's MPU and every region a bootloader or
    /// the reset left enabled, place the thread's guard region at `rbar`,
    /// a value of `rbar`, and the main stack's at `main_stack_low`, and
    /// enable the MPU. O(n) in the MPU's regions. Panics on a core with
    /// fewer than two MPU regions.
    ///
    /// # Safety
    /// The calling core runs no thread, and `rbar` places the guard of the
    /// thread it starts. `main_stack_low` is aligned to
    /// `MAIN_STACK_GUARD_SIZE`, and the main stack's lowest
    /// `MAIN_STACK_GUARD_SIZE` bytes from it up hold no data.
    pub unsafe fn enable(rbar: u32, main_stack_low: usize) {
        let main_region = regions()
            .checked_sub(2)
            .expect("MPU stack guards on a core with fewer than two MPU regions");
        // SAFETY: `MPU::PTR` is the MPU's fixed address. The core runs on
        // the default memory map while the MPU is disabled, and no thread
        // runs whose stack a region change moves away from. Each RNR write
        // selects the region the following RASR write disables; each RBAR
        // write selects the guard region the following RASR write
        // configures.
        unsafe {
            let mpu = &*MPU::PTR;
            mpu.ctrl.write(0);
            cortex_m::asm::dsb();
            cortex_m::asm::isb();
            for region in 0..regions() {
                mpu.rnr.write(region);
                mpu.rasr.write(0);
            }
            mpu.rbar
                .write(main_stack_low as u32 | RBAR_VALID | main_region);
            mpu.rasr.write(RASR_MAIN_GUARD);
            mpu.rbar.write(rbar);
            mpu.rasr.write(RASR_GUARD);
            mpu.ctrl.write(CTRL_ENABLE | CTRL_PRIVDEFENA);
        }
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct Context {
    // Caller saved registers r0, r1, r2, r3, r12, lr, pc are pushed
    // into thread stack on interrupt. Thread context stores all callee
    // saved registers.

    // Register
    // r4-r11     Local variables
    r4: u32,
    r5: u32,
    r6: u32,
    r7: u32,
    r8: u32,
    r9: u32,
    r10: u32,
    r11: u32,
    // Link register at the interrupt handler.
    // Contains information of what was stored in thread stack.
    lr: u32,

    // Stack top (r13) at offset 9 * 4
    sp: u32,

    // Thread current interrupt priority threshold at offset 10 * 4
    basepri: u32,

    // Callee saved FPU registers starting from offset 11 * 4
    #[cfg(target_feature = "fpregs")]
    s16: f32,
    #[cfg(target_feature = "fpregs")]
    s17: f32,
    #[cfg(target_feature = "fpregs")]
    s18: f32,
    #[cfg(target_feature = "fpregs")]
    s19: f32,
    #[cfg(target_feature = "fpregs")]
    s20: f32,
    #[cfg(target_feature = "fpregs")]
    s21: f32,
    #[cfg(target_feature = "fpregs")]
    s22: f32,
    #[cfg(target_feature = "fpregs")]
    s23: f32,
    #[cfg(target_feature = "fpregs")]
    s24: f32,
    #[cfg(target_feature = "fpregs")]
    s25: f32,
    #[cfg(target_feature = "fpregs")]
    s26: f32,
    #[cfg(target_feature = "fpregs")]
    s27: f32,
    #[cfg(target_feature = "fpregs")]
    s28: f32,
    #[cfg(target_feature = "fpregs")]
    s29: f32,
    #[cfg(target_feature = "fpregs")]
    s30: f32,
    #[cfg(target_feature = "fpregs")]
    s31: f32,

    // The check of the thread's stack, armed by `_switch_context` and
    // `start_first_thread`: the stack's low end for `PSPLIM` on ARMv8-M
    // Mainline, the RBAR word of its guard region under `mpu-stack-guard`.
    #[cfg(any(target_feature = "v8m.main", feature = "mpu-stack-guard"))]
    stack_guard: u32,
}

impl ContextInfo for Context {
    fn stack_top_ptr(&self) -> *const u8 {
        self.sp as *const _
    }

    /// The return address in the exception frame at `sp`, which the
    /// exception that switched the thread out stacked, or `init` built.
    unsafe fn saved_pc(&self) -> Option<usize> {
        // SAFETY: the caller's contract: a switched-out thread's `sp` points
        // at its basic exception frame, whose seventh word is the return
        // address.
        Some(unsafe { (self.sp as *const u32).add(6).read() } as usize)
    }

    unsafe fn init(
        _name: &'static str,
        main_fn: *const (),
        argument: Option<*const u8>,
        stack_ptr: *const u8,
        stack_size: usize,
        context: *mut Self,
    ) {
        // The low end of the stack: the `PSPLIM` value, or the base of the
        // guard region, aligned to `MPU_GUARD_SIZE` by `StackMemory`.
        let low = stack_ptr as usize - stack_size;
        #[cfg(not(any(target_feature = "v8m.main", feature = "mpu-stack-guard")))]
        let _ = low;
        unsafe {
            #[cfg(target_feature = "v8m.main")]
            {
                (*context).stack_guard = low as u32;
            }
            #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
            {
                (*context).stack_guard = mpu_guard::rbar(low);
            }
            (*context).r4 = 0;
            (*context).r5 = 0;
            (*context).r6 = 0;
            (*context).r7 = 0;
            (*context).r8 = 0;
            (*context).r9 = 0;
            (*context).r10 = 0;
            (*context).r11 = 0;
            (*context).lr = 0xFFFFFFFD;

            #[cfg(target_feature = "fpregs")]
            {
                (*context).s16 = 0.0f32;
                (*context).s17 = 0.0f32;
                (*context).s18 = 0.0f32;
                (*context).s19 = 0.0f32;
                (*context).s20 = 0.0f32;
                (*context).s21 = 0.0f32;
                (*context).s22 = 0.0f32;
                (*context).s23 = 0.0f32;
                (*context).s24 = 0.0f32;
                (*context).s25 = 0.0f32;
                (*context).s26 = 0.0f32;
                (*context).s27 = 0.0f32;
                (*context).s28 = 0.0f32;
                (*context).s29 = 0.0f32;
                (*context).s30 = 0.0f32;
                (*context).s31 = 0.0f32;
            }

            // Allocate exception frame from thread stack
            let frame_ptr = stack_ptr.sub(core::mem::size_of::<cortex_m_rt::ExceptionFrame>())
                as *mut cortex_m_rt::ExceptionFrame;
            (*context).sp = frame_ptr as u32;
            // A thread starts with BASEPRI 0, masking nothing: it holds
            // no ceiling, whatever its builder holds.
            (*context).basepri = 0;

            (*frame_ptr).set_r0(argument.unwrap_or(core::ptr::null()) as u32);
            (*frame_ptr).set_r1(0);
            (*frame_ptr).set_r2(0);
            (*frame_ptr).set_r3(0);
            (*frame_ptr).set_r12(0);
            (*frame_ptr).set_lr(on_abort as *const () as u32);
            (*frame_ptr).set_pc(main_fn as u32);
            // TODO: disable FPU at thread startup because not pushing FPU context
            (*frame_ptr).set_xpsr(0x01000000);
        }
    }
}

#[repr(C)]
#[derive(PartialEq, Eq, Copy, Clone, Debug, defmt::Format)]
pub enum FaultKind {
    HardFault = 3,
    MemManage = 4,
    BusFault = 5,
    UsageFault = 6,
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

/// A fault exception, with the registers the core stacked and the fault
/// status registers it latched.
#[derive(PartialEq, Eq, Copy, Clone, Fault)]
#[fault(domain = scars_fault::domain::CORTEX_M_EXCEPTION)]
#[fault("Cortex-M {kind:?}")]
pub struct CortexMFault {
    /// The exception the core took.
    #[fault(number)]
    pub kind: FaultKind,
    /// The registers the core stacked; `None` when stacking itself
    /// faulted (CFSR's `STKERR`, `MSTKERR` or `STKOF`), and the frame
    /// holds no registers.
    pub frame: Option<ExceptionFrame>,
    /// The EXC_RETURN value of the exception entry. Bit 2 set: the core
    /// stacked the frame on the process stack, in a thread; clear: on the
    /// main stack, in a handler or before the first thread.
    pub exc_return: u32,
    /// The Configurable Fault Status Register: the MemManage, BusFault and
    /// UsageFault causes.
    pub cfsr: u32,
    /// The HardFault Status Register: `FORCED` when a configurable fault
    /// escalated to HardFault.
    pub hfsr: u32,
    /// The faulting data address of a MemManage fault, when CFSR's
    /// `MMARVALID` holds.
    pub mmfar: Option<u32>,
    /// The faulting data address of a precise BusFault, when CFSR's
    /// `BFARVALID` holds.
    pub bfar: Option<u32>,
}

#[doc(hidden)]
pub const CFSR_MMARVALID: u32 = 1 << 7;
const CFSR_BFARVALID: u32 = 1 << 15;
/// CFSR's `MSTKERR`, `STKERR` and `STKOF`: the core faulted while stacking
/// the exception frame.
#[doc(hidden)]
pub const CFSR_STACKING: u32 = (1 << 4) | (1 << 12) | (1 << 20);
/// Whether the main stack's guard is an MPU region at cortex-m-rt's
/// `_stack_end`: ARMv7-M with `mpu-stack-guard`.
#[doc(hidden)]
pub const MAIN_STACK_MPU_GUARD: bool = cfg!(all(
    not(target_feature = "v8m.main"),
    feature = "mpu-stack-guard"
));

/// The CFSR and HFSR bits the report names.
const CFSR_BITS: [(u32, &str); 18] = [
    (0, "IACCVIOL: instruction access violation"),
    (1, "DACCVIOL: data access violation"),
    (3, "MUNSTKERR: MemManage fault on unstacking"),
    (4, "MSTKERR: MemManage fault on stacking"),
    (5, "MLSPERR: MemManage fault on lazy FP state preservation"),
    (8, "IBUSERR: instruction bus error"),
    (9, "PRECISERR: precise data bus error"),
    (10, "IMPRECISERR: imprecise data bus error"),
    (11, "UNSTKERR: BusFault on unstacking"),
    (12, "STKERR: BusFault on stacking"),
    (13, "LSPERR: BusFault on lazy FP state preservation"),
    (16, "UNDEFINSTR: undefined instruction"),
    (17, "INVSTATE: invalid EPSR state"),
    (18, "INVPC: invalid EXC_RETURN"),
    (19, "NOCP: coprocessor disabled or absent"),
    (20, "STKOF: stack limit reached"),
    (24, "UNALIGNED: unaligned access"),
    (25, "DIVBYZERO: division by zero"),
];
const HFSR_BITS: [(u32, &str); 3] = [
    (1, "VECTTBL: vector table read fault"),
    (30, "FORCED: a configurable fault escalated"),
    (31, "DEBUGEVT: debug event"),
];

impl CortexMFault {
    /// Writes the fault's registers and the named status bits through
    /// defmt.
    pub fn report(&self) {
        let stack = if self.exc_return & (1 << 2) != 0 {
            "process stack"
        } else {
            "main stack"
        };
        match &self.frame {
            Some(frame) => {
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
            None => defmt::error!("  {} while stacking on the {=str}", self.kind, stack),
        }
        defmt::error!(
            "  cfsr {=u32:#010x}, hfsr {=u32:#010x}",
            self.cfsr,
            self.hfsr
        );
        for (bit, name) in CFSR_BITS {
            if self.cfsr & (1 << bit) != 0 {
                defmt::error!("    {=str}", name);
            }
        }
        for (bit, name) in HFSR_BITS {
            if self.hfsr & (1 << bit) != 0 {
                defmt::error!("    {=str}", name);
            }
        }
        if let Some(address) = self.mmfar {
            defmt::error!("  mmfar {=u32:#010x}", address);
        }
        if let Some(address) = self.bfar {
            defmt::error!("  bfar {=u32:#010x}", address);
        }
    }
}

/// Report the fault exception the core is taking through the kernel's
/// hardware exception path: a [`CortexMFault`] of the exception number in
/// ICSR, with the registers stacked at `frame` and the fault status
/// registers. Entered from a fault vector of `H` alone, which passes the
/// frame's address and the EXC_RETURN value of the exception entry.
///
/// # Safety
/// `frame` is the address the exception entry stacked its frame at, and
/// `exc_return` the EXC_RETURN value of that entry. The frame lies at the
/// stack pointer, or after a main stack overflow at the main stack's low
/// end, below the stack pointer by more than this function's frame.
pub unsafe extern "C" fn fault_exception<H>(frame: *const ExceptionFrame, exc_return: u32) -> !
where
    H: CoreController<Context = Context, HardwareError = CortexMFault>,
{
    use scars_khal::callbacks::KernelCallbacks;
    // SAFETY: `SCB::PTR` is the System Control Block's fixed address, and
    // reads of its status registers have no side effect.
    let scb = unsafe { &*cortex_m::peripheral::SCB::PTR };
    let kind = match scb.icsr.read() & 0x1FF {
        4 => FaultKind::MemManage,
        5 => FaultKind::BusFault,
        6 => FaultKind::UsageFault,
        _ => FaultKind::HardFault,
    };
    let cfsr = scb.cfsr.read();
    let fault = CortexMFault {
        kind,
        frame: (cfsr & CFSR_STACKING == 0).then(|| {
            // SAFETY: the caller's contract, and the stacking completed:
            // the frame's memory holds the stacked registers. No call
            // precedes the read that could write below this function's
            // frame.
            unsafe { frame.read() }
        }),
        exc_return,
        cfsr,
        hfsr: scb.hfsr.read(),
        mmfar: (cfsr & CFSR_MMARVALID != 0).then(|| scb.mmfar.read()),
        bfar: (cfsr & CFSR_BFARVALID != 0).then(|| scb.bfar.read()),
    };
    // SAFETY: `H`'s vectors are linked into the kernel built with `H` as
    // its khal, whose `HardwareError` is `CortexMFault`.
    unsafe { H::kernel_exception_handler(&fault) }
}

const CCR_DIV_0_TRP: u32 = 1 << 4;
/// CCR's `STKOFHFNMIGN`: HardFault and NMI ignore the stack limits.
#[cfg(target_feature = "v8m.main")]
const CCR_STKOFHFNMIGN: u32 = 1 << 10;
const SHCSR_MEMFAULTENA: u32 = 1 << 16;
const SHCSR_BUSFAULTENA: u32 = 1 << 17;
const SHCSR_USGFAULTENA: u32 = 1 << 18;

/// Enable the calling core's MemManage, BusFault and UsageFault handlers
/// and its trap on integer division by zero. A configurable fault then
/// takes the handler of its kind, at priority 0, and escalates to
/// HardFault where that handler cannot run: under PRIMASK, from a
/// handler at priority 0, and during another fault.
pub fn enable_fault_exceptions() {
    // SAFETY: `SCB::PTR` is the System Control Block's fixed address; the
    // writes set enable bits of the calling core's handlers, which the
    // vectors of this crate's khals serve.
    unsafe {
        let scb = &*cortex_m::peripheral::SCB::PTR;
        scb.ccr.modify(|ccr| ccr | CCR_DIV_0_TRP);
        scb.shcsr
            .modify(|shcsr| shcsr | SHCSR_MEMFAULTENA | SHCSR_BUSFAULTENA | SHCSR_USGFAULTENA);
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}

/// The body of a naked fault vector: branches to `$entry`, a
/// [`fault_exception`], with the exception frame in r0 and EXC_RETURN in
/// r1.
///
/// The vector runs on entry with LR holding EXC_RETURN, whose bit 2
/// selects the stack the core stacked the frame on: the process stack
/// when set, the main stack when clear. The vector pushes nothing, so the
/// selected stack pointer is the frame's address, and `$entry` runs on
/// the stack the frame is on.
///
/// A fault that overflowed the main stack sets MSP to the top of the
/// calling core's main stack, the frames below it discarded: a frame on
/// the main stack with CFSR's `MSTKERR`, `STKERR` or `STKOF`, the
/// stacking faulted or on ARMv8-M Mainline an instruction moved MSP below
/// `MSPLIM`, or under `mpu-stack-guard` with `MMARVALID`, `MMFAR` in the
/// main stack's guard, the [`MAIN_STACK_GUARD_SIZE`] bytes from
/// cortex-m-rt's `_stack_end` up, and the frame less than
/// `MAIN_STACK_GUARD_SIZE` bytes above the guard. The kernel's fault path
/// does not return, so no handler resumes on the discarded frames. The
/// frame stays at the main stack's low end, below MSP; `fault_exception`
/// reads it before it calls into the kernel.
///
/// `stack_top`, assembly lines, load the top of the calling core's main
/// stack into r2, aligned to 8 bytes, write no register but r2 and r3,
/// and define no label; by default cortex-m-rt's `_stack_start`, the top
/// of the main stack of a single core. The vector writes r0 to r3 and
/// MSP; a fault vector does not return to the faulting context.
#[doc(hidden)]
#[macro_export]
macro_rules! fault_vector {
    ($entry:path) => {
        $crate::fault_vector!($entry, stack_top = "ldr r2, =_stack_start")
    };
    ($entry:path, stack_top = $($stack_top:literal),+ $(,)?) => {
        ::core::arch::naked_asm!(
            "tst lr, #4",
            "bne 2f",
            "mrs r0, msp",
            "ldr r3, =0xe000ed28", // CFSR
            "ldr r2, [r3]",
            "ldr r1, ={stacking}",
            "tst r2, r1",
            "bne 1f",
            ".if {mpu_guard}",
            "tst r2, #{mmarvalid}",
            "beq 3f",
            "ldr r1, [r3, #12]", // MMFAR
            "ldr r2, =_stack_end",
            "subs r1, r1, r2",
            "cmp r1, #{guard_size}",
            "bhs 3f",
            "add r2, r2, #{frame_bound}",
            "cmp r0, r2",
            "blo 1f",
            ".endif",
            "b 3f",
            "1:",
            $($stack_top,)+
            "msr msp, r2",
            "b 3f",
            "2:",
            "mrs r0, psp",
            "3:",
            "mov r1, lr",
            "b {entry}",
            entry = sym $entry,
            stacking = const $crate::CFSR_STACKING,
            mpu_guard = const $crate::MAIN_STACK_MPU_GUARD as u32,
            mmarvalid = const $crate::CFSR_MMARVALID,
            guard_size = const $crate::MAIN_STACK_GUARD_SIZE,
            frame_bound = const 2 * $crate::MAIN_STACK_GUARD_SIZE,
        )
    };
}

/// Arm the stack checks of the calling core and switch to the idle
/// thread. ARMv8-M Mainline: `MSPLIM` at
/// [`MAIN_STACK_GUARD_SIZE`] bytes above `main_stack_low`, with CCR's
/// `STKOFHFNMIGN` set, and `PSPLIM` at the idle thread's limit.
/// ARMv7-M with `mpu-stack-guard`: the MPU guards of the main stack's
/// lowest `MAIN_STACK_GUARD_SIZE` bytes and of the idle thread's stack.
///
/// # Safety
/// As `CoreController::start_first_thread`. `main_stack_low` is the low
/// end of the calling core's main stack, aligned to
/// `MAIN_STACK_GUARD_SIZE` under `mpu-stack-guard` and to 8 bytes on
/// ARMv8-M Mainline; the main stack's lowest `MAIN_STACK_GUARD_SIZE`
/// bytes from it up hold no data, and MSP lies above them.
pub unsafe fn start_first_thread(idle_context: *mut Context, main_stack_low: usize) -> ! {
    // The stack checks, armed ahead of the switch to the idle thread's
    // stack. `PSPLIM` takes the limit while PSP is unused: the asm writes
    // PSP above it. `MSPLIM` takes a limit below MSP, the caller's
    // contract.
    #[cfg(target_feature = "v8m.main")]
    // SAFETY: the caller's contract: `idle_context` is initialized, the
    // core runs no thread on PSP, and MSP lies above the main stack's
    // limit. `SCB::PTR` is the System Control Block's fixed address; the
    // CCR write sets a bit of the calling core's own register.
    unsafe {
        asm!(
            "msr msplim, {}",
            in(reg) main_stack_low + MAIN_STACK_GUARD_SIZE,
            options(nomem, nostack)
        );
        let scb = &*cortex_m::peripheral::SCB::PTR;
        scb.ccr.modify(|ccr| ccr | CCR_STKOFHFNMIGN);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        asm!("msr psplim, {}", in(reg) (*idle_context).stack_guard, options(nomem, nostack));
    }
    #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
    // SAFETY: the caller's contract: `idle_context` is initialized, the
    // core runs no thread, and `main_stack_low` bounds a guard of no data.
    unsafe {
        mpu_guard::enable((*idle_context).stack_guard, main_stack_low);
    }
    #[cfg(not(any(target_feature = "v8m.main", feature = "mpu-stack-guard")))]
    let _ = main_stack_low;
    unsafe {
        asm!(
            // Stash idle_context in r6 so the basepri load below can
            // reach the context after `ldmia` clobbers r0 with frame.r0.
            "mov r6, r0",

            // Read the thread stack pointer from the context.
            "ldr r4, [r6, #9*4]",

            // Read PC from stack
            "ldr r5, [r4, #6*4]",

            // Read LR from stack
            "ldr lr, [r4, #5*4]",

            "ldmia r4, {{r0-r3, r12}}",

            // Pop exception frame from the stack
            "add r4, r4, #8*4",

            // Set process stack pointer to thread stack bottom
            "msr psp, r4",
            // Make sure that stack pointer is set before enabling use of it
            "isb",

            // Enable process stack pointer
            // FPU context is not active, because FPU registers were not stored in context init.
            "mov r4, #2",
            "msr control, r4",

            // Restore basepri register from the stashed context pointer.
            "ldr r4, [r6, #10 * 4]",
            "msr basepri, r4",
            "dsb",
            "isb",

            // Jump to thread main
            "bx r5",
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
    {
        if exit_code == 0 {
            semihosting::process::exit(0);
        }

        // ARM reserves ADP_Stopped_ApplicationExit for a run that ended
        // without error, and a host classifies the run by that reason and
        // not by the subcode beside it. A failure reported through it is
        // read as a pass, so report one through a runtime-error reason.
        semihosting::sys::arm_compat::sys_exit_extended(
            semihosting::sys::arm_compat::ExitReason::ADP_Stopped_RunTimeErrorUnknown,
            exit_code as usize,
        );

        // A host without SYS_EXIT_EXTENDED returns from the call above.
        // `process::exit` then falls back to plain SYS_EXIT, which it
        // already reports with a runtime-error reason for a non-zero code.
        semihosting::process::exit(exit_code);
    }

    #[cfg(not(feature = "semihosting"))]
    loop {
        cortex_m::asm::wfi();
    }
}

/// Print `report` through defmt, then end the run with the exit code of
/// the fault's code.
pub fn on_fault<H: CoreController<HardwareError = CortexMFault>>(report: &FaultReport<'_, H>) -> ! {
    report_fault(report);
    on_exit(report.error.code().exit_code())
}

/// Print `report` through defmt: the kernel's report, and a fault
/// exception's registers. The report half of `on_fault`, for a platform
/// that ends the run its own way.
pub fn report_fault<H: CoreController<HardwareError = CortexMFault>>(report: &FaultReport<'_, H>) {
    scars_khal::fault::report(report);
    if let Some(fault) = report.hardware {
        fault.report();
    }
}

pub fn on_idle() {
    cortex_m::asm::wfi();
}

/// Active-idle hook for KHALs that need the CPU observable to a
/// SWD-driven RTT poller even when no thread is runnable. On STM32F1
/// (Cortex-M3) `wfi` puts the core in a sleep state that probe-rs's
/// RTT polling cannot observe — kernel-timer output is generated by
/// the firmware but never reaches the host until a halt event. F1
/// uses this in place of `on_idle`; F4 / H7 are unaffected.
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

/// Lower PendSV to the lowest hardware priority. Must be called once
/// during HAL init before any context switch is requested.
///
/// Cortex-M's reset value for PendSV's priority byte is 0 (highest),
/// which would let PendSV preempt every other ISR mid-handler — the
/// scheduler relies on context switches happening only after every
/// other exception has finished. Writing `0xFF` selects the lowest
/// priority regardless of how many priority bits the implementation
/// supports (the unused low bits are ignored).
pub fn init_pendsv_priority(scb: &mut cortex_m::peripheral::SCB) {
    unsafe {
        scb.set_priority(cortex_m::peripheral::scb::SystemHandler::PendSV, 0xFF);
    }
}

#[macro_export]
macro_rules! impl_core_controller {
    // Default: use `$crate::on_idle()` (wfi) as the idle hook.
    ($struct_name:ident) => {
        $crate::impl_core_controller!($struct_name, on_idle = $crate::on_idle());
    };
    // Override variant: KHAL supplies its own idle expression. Used by
    // scars-khal-stm32f1, which can't use wfi for the RTT-streaming
    // reason documented on `on_idle_active`.
    ($struct_name:ident, on_idle = $on_idle:expr) => {
        // Single-core current-thread-context slot. Multi-core KHALs
        // (e.g. scars-khal-rp2350) must NOT use `impl_core_controller!`
        // — they hand-write the trampolines below with their own
        // CPUID-indexed asm.
        //
        // The slot is no_mangle so this crate's other naked-asm sites
        // (e.g. TIM2 trampolines in scars-khal-stm32f4) can resolve it
        // via `sym CURRENT_THREAD_CONTEXT` in `naked_asm!`. No
        // Rust API outside the macro reads it.
        #[unsafe(no_mangle)]
        static CURRENT_THREAD_CONTEXT: ::core::sync::atomic::AtomicPtr<$crate::Context> =
            ::core::sync::atomic::AtomicPtr::new(::core::ptr::null_mut());

        /// SVC exception handler. Calls `_kernel_syscall_handler` with
        /// the syscall id and 3 args the SVC site passed in r0–r3, read
        /// from the caller's exception frame on PSP: SVCall tail-chains
        /// from an exception taken ahead of it with r0–r3 as that
        /// handler left them, and the frame holds the caller's. The
        /// caller is a thread, on PSP.
        #[unsafe(naked)]
        #[unsafe(export_name = "SVCall")]
        #[unsafe(link_section = ".SVCall.user")]
        pub unsafe extern "C" fn _scars_svcall() {
            ::core::arch::naked_asm!(
                "push   {{r4, r5, r6, lr}}",        // r5, r6 alignment padding
                "ldr    r4, ={slot}",
                "ldr    r4, [r4]",                  // r4 = old Context*
                "mrs    r3, psp",
                "ldm    r3, {{r0-r3}}",             // frame's r0–r3; base in list, no writeback
                "bl     _kernel_syscall_handler",
                "mrs    r1, psp",
                "str    r0, [r1]",                  // write return value to PSP[0]
                "ldr    r0, ={slot}",
                "ldr    r1, [r0]",                  // r1 = new Context*
                "mov    r0, r4",                    // r0 = old Context*
                "pop    {{r4, r5, r6, lr}}",
                "b      _switch_context",
                slot = sym CURRENT_THREAD_CONTEXT,
            );
        }

        #[unsafe(naked)]
        #[unsafe(export_name = "PendSV")]
        #[unsafe(link_section = ".PendSV.user")]
        pub unsafe extern "C" fn _scars_pendsv() {
            ::core::arch::naked_asm!(
                "push   {{r4, r5, r6, lr}}",
                "ldr    r4, ={slot}",
                "ldr    r4, [r4]",                  // r4 = old Context*
                "bl     _kernel_service_call_handler",
                "ldr    r0, ={slot}",
                "ldr    r1, [r0]",                  // r1 = new Context*
                "mov    r0, r4",                    // r0 = old Context*
                "pop    {{r4, r5, r6, lr}}",
                "b      _switch_context",
                slot = sym CURRENT_THREAD_CONTEXT,
            );
        }

        #[unsafe(naked)]
        #[unsafe(export_name = "DefaultHandler")]
        #[unsafe(link_section = ".DefaultHandler.user")]
        pub unsafe extern "C" fn _scars_default_handler() {
            ::core::arch::naked_asm!(
                "push   {{r4, lr}}",                // r4 alignment padding
                "bl     _kernel_interrupt_handler",
                "pop    {{r4, lr}}",
                "bx     lr",
            );
        }

        /// HardFault vector: passes the exception frame and EXC_RETURN to
        /// `fault_exception`, which reports the fault through the kernel's
        /// hardware exception path.
        #[unsafe(export_name = "HardFault")]
        #[unsafe(link_section = ".HardFault.user")]
        #[unsafe(naked)]
        pub unsafe extern "C" fn _scars_hard_fault() -> ! {
            $crate::fault_vector!($crate::fault_exception::<$struct_name>)
        }

        /// MemManage vector: as `_scars_hard_fault`.
        #[unsafe(export_name = "MemoryManagement")]
        #[unsafe(naked)]
        pub unsafe extern "C" fn _scars_mem_manage_fault() -> ! {
            $crate::fault_vector!($crate::fault_exception::<$struct_name>)
        }

        /// BusFault vector: as `_scars_hard_fault`.
        #[unsafe(export_name = "BusFault")]
        #[unsafe(naked)]
        pub unsafe extern "C" fn _scars_bus_fault() -> ! {
            $crate::fault_vector!($crate::fault_exception::<$struct_name>)
        }

        /// UsageFault vector: as `_scars_hard_fault`.
        #[unsafe(export_name = "UsageFault")]
        #[unsafe(naked)]
        pub unsafe extern "C" fn _scars_usage_fault() -> ! {
            $crate::fault_vector!($crate::fault_exception::<$struct_name>)
        }

        impl ::scars_khal::CoreController for $struct_name {
            type StackMemory<const SIZE: usize> = $crate::StackMemory<SIZE>;
            const MIN_STACK_SIZE: usize = $crate::MIN_STACK_SIZE;
            const STACK_GUARD_SIZE: Option<usize> = $crate::STACK_GUARD_SIZE;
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
                // Populate the slot before the arch asm hands off to
                // the idle thread; once we're in asm any exception
                // will load this pointer via the getter.
                // SAFETY: the caller's contract: the idle thread's context,
                // current from here on.
                unsafe {
                    <Self as ::scars_khal::CoreController>::set_current_thread_context(idle_context);
                }
                $crate::enable_fault_exceptions();
                unsafe extern "C" {
                    /// cortex-m-rt's low end of the main stack. The khal's
                    /// linker script places it, or checks the value a
                    /// `memory.x` sets, aligned as `start_first_thread`
                    /// requires, with the main stack's guard above it.
                    static _stack_end: u8;
                }
                // SAFETY: the caller's contract, and the khal's linker
                // script checks that `_stack_end` and the guard above it
                // lie below `_stack_start`, MSP's reset value.
                unsafe { $crate::start_first_thread(idle_context, &raw const _stack_end as usize) }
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
                CURRENT_THREAD_CONTEXT
                    .load(::core::sync::atomic::Ordering::Relaxed) as *const _
            }

            #[inline(always)]
            unsafe fn set_current_thread_context(context: *const Self::Context) {
                CURRENT_THREAD_CONTEXT.store(
                    context as *mut _,
                    ::core::sync::atomic::Ordering::Relaxed,
                );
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

/// Context-switch primitive entered from `b _switch_context` at the
/// tail of every exception handler. `r0` is the outgoing thread's
/// `Context*`, `r1` the incoming one. Returns via `bx lr` performing
/// the parent exception's `EXC_RETURN`.
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = "._switch_context.user")]
pub unsafe extern "C" fn _switch_context(_old: *mut Context, _new: *const Context) {
    naked_asm!(
        "cmp    r0, r1",
        "it     eq",
        "beq    0f",
        // Save callee saved registers
        "stmia  r0, {{r4-r11, lr}}",
        #[cfg(target_feature = "fpregs")]
        ".fpu vfpv4-d16",
        #[cfg(target_feature = "fpregs")]
        "add    r2, r0, #11*4",
        #[cfg(target_feature = "fpregs")]
        "tst    lr, #0x10",
        #[cfg(target_feature = "fpregs")]
        "it     eq",
        #[cfg(target_feature = "fpregs")]
        "vstmiaeq r2, {{s16-s31}}",
        // Store process stack pointer to context
        "mrs    r2, psp",
        "str    r2, [r0, #9 * 4]",
        // Store basepri register to context
        "mrs    r2, basepri",
        "str    r2, [r0, #10 * 4]",
        // Restore new context
        // Arm the incoming thread's stack check ahead of its PSP:
        // `PSPLIM` holds its limit before PSP takes a value above it,
        // and the guard region moves to its stack. The RBAR word's VALID
        // bit selects the guard region in RNR, and RNR takes back the
        // value it held ahead of the write. r2, r3 and r12 are
        // caller-saved, restored by the exception return.
        #[cfg(target_feature = "v8m.main")]
        "ldr    r2, [r1, #{guard}]",
        #[cfg(target_feature = "v8m.main")]
        "msr    psplim, r2",
        #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
        "ldr    r2, [r1, #{guard}]",
        #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
        "movw   r3, #0xed98", // MPU_RNR, MPU_RBAR 4 bytes up
        #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
        "movt   r3, #0xe000",
        #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
        "ldr    r12, [r3]",
        #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
        "str    r2, [r3, #4]",
        #[cfg(all(not(target_feature = "v8m.main"), feature = "mpu-stack-guard"))]
        "str    r12, [r3]",
        // Restore psp from context 'sp'
        "ldr    r2, [r1, #9 * 4]",
        "msr    psp, r2",
        // Restore callee saved registers
        "ldmia  r1, {{r4-r11, lr}}",
        #[cfg(target_feature = "fpregs")]
        "add    r2, r1, #11*4",
        #[cfg(target_feature = "fpregs")]
        "tst    lr, #0x10",
        #[cfg(target_feature = "fpregs")]
        "it     eq",
        #[cfg(target_feature = "fpregs")]
        "vldmiaeq r2, {{s16-s31}}",
        // Restore basepri
        "ldr    r2, [r1, #10 * 4]",
        "msr    basepri, r2",
        "dsb",
        "isb",
        "0:",
        "bx     lr",
        #[cfg(any(target_feature = "v8m.main", feature = "mpu-stack-guard"))]
        guard = const core::mem::offset_of!(Context, stack_guard),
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

#[exception]
unsafe fn DebugMonitor() -> ! {
    loop {}
}
