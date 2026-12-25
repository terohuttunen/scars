#![no_std]
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use scars_fault::Fault;
use scars_khal::FaultReport;
use scars_khal::*;

global_asm!(
    include_str!("trap.S"),
    stack_guard = const STACK_GUARD_SIZE.is_some() as usize,
    stack_guard_offset = const STACK_GUARD_OFFSET,
    isr_guard_size = const PMP_GUARD_SIZE,
);

/// Bytes of the PMP stack guard: a NAPOT region of 32 bytes.
pub const PMP_GUARD_SIZE: usize = 32;

/// How a khal on this crate checks the low end of a thread stack, its
/// `CoreController::STACK_GUARD_SIZE`: with `pmp-stack-guard`, a guard of
/// [`PMP_GUARD_SIZE`] bytes in PMP entry 1; otherwise no check.
#[cfg(feature = "pmp-stack-guard")]
pub const STACK_GUARD_SIZE: Option<usize> = Some(PMP_GUARD_SIZE);
#[cfg(not(feature = "pmp-stack-guard"))]
pub const STACK_GUARD_SIZE: Option<usize> = None;

/// The memory of a thread stack of a khal on this crate, its
/// `CoreController::StackMemory`: `SIZE` bytes aligned to 16, the
/// psABI's, or with a PMP guard to [`PMP_GUARD_SIZE`], the alignment of
/// its NAPOT region.
#[repr(C)]
#[cfg_attr(feature = "pmp-stack-guard", repr(align(32)))]
#[cfg_attr(not(feature = "pmp-stack-guard"), repr(align(16)))]
pub struct StackMemory<const SIZE: usize>([u8; SIZE]);

/// `StackMemory` aligns each thread stack's guard region to its size.
#[cfg(feature = "pmp-stack-guard")]
const _: () = assert!(core::mem::align_of::<StackMemory<0>>() == PMP_GUARD_SIZE);

/// The offset of `RISCVTrapFrame::stack_guard`, which `trap.S` writes into
/// `pmpaddr1`; 0 without the field, where `trap.S` writes nothing.
#[cfg(feature = "pmp-stack-guard")]
const STACK_GUARD_OFFSET: usize = core::mem::offset_of!(RISCVTrapFrame, stack_guard);
#[cfg(not(feature = "pmp-stack-guard"))]
const STACK_GUARD_OFFSET: usize = 0;

/// The stack guards in the PMP. Threads run in machine mode with
/// `mstatus.MPRV` set: the `mret` into a thread leaves `mstatus.MPP` at
/// user mode, so the thread's loads and stores are checked as user-mode
/// accesses against the PMP entries. A trap from a thread sets `MPP` to
/// machine mode, which the locked entry alone checks; a handler that a
/// nested trap's `mret` returns to runs with `MPP` at user mode, checked
/// against every entry on the ISR stack.
///
/// Entry 0 is the ISR stack's guard, a locked NAPOT region without
/// permissions over the stack's lowest [`PMP_GUARD_SIZE`] bytes, from the
/// linker script's `_isr_stack_start` up: the lock checks machine-mode
/// accesses against it, and keeps the entry until the hart resets.
/// Entry 1 is the running thread's guard, a NAPOT region without
/// permissions, which `trap.S` moves at each switch. Entry 2 grants every
/// permission over the whole address space. The lowest matching entry
/// decides an access.
///
/// A handler that overflows the ISR stack takes an access fault in
/// machine mode, a nested trap. In `trap.S`, a nested trap whose frame
/// does not fit above the guard saves none: a fault runs from the top of
/// the ISR stack, and an interrupt or environment call takes a store
/// access fault at the guard's low end, which does the same.
#[cfg(feature = "pmp-stack-guard")]
mod pmp_guard {
    use super::PMP_GUARD_SIZE;
    use core::arch::asm;

    unsafe extern "C" {
        /// The low end of the ISR stack, aligned to `PMP_GUARD_SIZE`; its
        /// lowest `PMP_GUARD_SIZE` bytes hold no data.
        static _isr_stack_start: u8;
    }

    /// `pmpcfg0` byte 0: L, A = NAPOT, no permissions.
    const CFG_LOCKED_GUARD: usize = (1 << 7) | (0b11 << 3);
    /// `pmpcfg0` byte 1: A = NAPOT, no permissions.
    const CFG_GUARD: usize = 0b11 << 3;
    /// `pmpcfg0` byte 2: A = NAPOT, R, W and X.
    const CFG_ALL: usize = (0b11 << 3) | 0b111;
    /// `mstatus.MPRV`.
    const MSTATUS_MPRV: usize = 1 << 17;

    /// The `pmpaddr` value of the NAPOT guard region at `base`, aligned to
    /// `PMP_GUARD_SIZE`: the address bits above bit 1, and the trailing
    /// ones that encode the region's size.
    pub const fn napot(base: usize) -> usize {
        (base >> 2) | ((PMP_GUARD_SIZE >> 3) - 1)
    }

    /// Lock the ISR stack's guard into entry 0, place the thread's guard
    /// at `guard`, a value of `napot`, open the rest of the address space
    /// through entry 2, and set `mstatus.MPRV`.
    ///
    /// # Safety
    /// The hart runs no thread, and `guard` places the guard of the thread
    /// it starts. PMP entries 0 to 2 are unlocked and hold no region the
    /// running image relies on. `_isr_stack_start` is aligned to
    /// `PMP_GUARD_SIZE`, and the ISR stack's lowest `PMP_GUARD_SIZE`
    /// bytes hold no data.
    pub unsafe fn enable(guard: usize) {
        let isr_guard = napot(&raw const _isr_stack_start as usize);
        // SAFETY: the caller's contract frees entries 0 to 2, and the
        // writes leave entry 3 of `pmpcfg0` as it is. The ISR stack's
        // guard holds no data, and the trap entry sets `sp` above it.
        // `MPRV` takes effect for machine-mode accesses once `MPP` holds
        // user mode, and entry 2 then admits every access but the guards'.
        unsafe {
            asm!("csrw pmpaddr0, {}", in(reg) isr_guard, options(nomem, nostack));
            asm!("csrw pmpaddr1, {}", in(reg) guard, options(nomem, nostack));
            asm!("csrw pmpaddr2, {}", in(reg) usize::MAX, options(nomem, nostack));
            asm!("csrc pmpcfg0, {}", in(reg) 0xFF_FFFF, options(nomem, nostack));
            asm!(
                "csrs pmpcfg0, {}",
                in(reg) CFG_LOCKED_GUARD | (CFG_GUARD << 8) | (CFG_ALL << 16),
                options(nomem, nostack)
            );
            asm!("csrs mstatus, {}", in(reg) MSTATUS_MPRV, options(nomem, nostack));
        }
    }
}

/// `mstatus.MPIE`: the interrupt enable that `mret` restores into
/// `mstatus.MIE`.
const MSTATUS_MPIE: usize = 1 << 7;

/// The lowest bit of `mstatus.MPP`, bits 11..13: the privilege mode that
/// `mret` returns to.
const MSTATUS_MPP_SHIFT: usize = 11;

/// Mask machine interrupts on the calling hart (`mstatus.MIE`); `true`
/// when they were enabled before. The raw operation under
/// `acquire_local_lock`, which counts the nesting.
#[inline]
pub fn mask_interrupts() -> bool {
    let mstatus: usize;
    // SAFETY: clears `mstatus.MIE` and reads the previous `mstatus`;
    // touches no memory.
    unsafe { asm!("csrrci {}, mstatus, 0b1000", out(reg) mstatus) };
    mstatus & 0b1000 != 0
}

/// Unmask machine interrupts on the calling hart when `restore_state`
/// is `true`, the value a `mask_interrupts` returned; `false` leaves
/// them masked.
#[inline]
pub fn restore_interrupts(restore_state: bool) {
    if restore_state {
        // SAFETY: the matching `mask_interrupts` found interrupts
        // enabled.
        unsafe { riscv::register::mstatus::set_mie() }
    }
}

/// Take the local lock: mask machine interrupts on the calling hart (`mstatus.MIE`) and
/// count the nesting in `depth`; the outermost call saves in `saved`
/// whether they were enabled. `depth` and `saved` are the calling
/// hart's own, read and written by it alone with interrupts masked, so
/// `Relaxed` loads and stores suffice.
///
/// # Safety
/// The caller pairs the call with one later `release_local_lock` on the
/// same hart over the same `depth` and `saved`.
#[inline]
pub unsafe fn acquire_local_lock(depth: &AtomicU32, saved: &AtomicBool) {
    let was_enabled = mask_interrupts();
    let nesting = depth.load(Ordering::Relaxed);
    if nesting == 0 {
        saved.store(was_enabled, Ordering::Relaxed);
    }
    depth.store(nesting + 1, Ordering::Relaxed);
}

/// Release one acquisition of the local lock counted in `depth`; the
/// last sets `mstatus.MIE` again when `saved` holds that it was set.
/// Panics when the lock is not held.
///
/// # Safety
/// Pairs with an earlier `acquire_local_lock` on the same hart over the
/// same `depth` and `saved` that no other release has paired with.
#[inline]
pub unsafe fn release_local_lock(depth: &AtomicU32, saved: &AtomicBool) {
    let nesting = depth.load(Ordering::Relaxed);
    if nesting == 0 {
        panic!("release_local_lock without acquire_local_lock");
    }
    let nesting = nesting - 1;
    depth.store(nesting, Ordering::Relaxed);
    if nesting == 0 {
        restore_interrupts(saved.load(Ordering::Relaxed));
    }
}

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
    /// The `pmpaddr1` value of the thread's guard region, which `trap.S`
    /// writes on the switch to the thread.
    #[cfg(feature = "pmp-stack-guard")]
    stack_guard: usize,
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

    /// The `pc` the trap that switched the thread out saved, or `init`
    /// set.
    unsafe fn saved_pc(&self) -> Option<usize> {
        Some(self.pc)
    }

    unsafe fn init(
        _name: &'static str,
        main_fn: *const (),
        argument: Option<*const u8>,
        stack_ptr: *const u8,
        stack_size: usize,
        context: *mut Self,
    ) {
        // The guard's base, the low end of the stack, aligned to
        // `PMP_GUARD_SIZE` by `StackMemory`.
        let low = stack_ptr as usize - stack_size;
        #[cfg(not(feature = "pmp-stack-guard"))]
        let _ = low;
        // The `mret` into the thread enables interrupts and stays in
        // machine mode.
        let mstatus: usize =
            MSTATUS_MPIE | ((riscv::register::mstatus::MPP::Machine as usize) << MSTATUS_MPP_SHIFT);
        unsafe {
            (*context).gp_regs = [0; 29];
            (*context).gp_regs[0] = on_abort as *const () as usize;
            (*context).gp_regs[1] = stack_ptr as usize;
            (*context).gp_regs[7] = argument.map(|a| a as usize).unwrap_or(0);
            (*context).pc = main_fn as usize;
            (*context).mstatus = mstatus;
            (*context).interrupt_threshold = 0;
            #[cfg(feature = "pmp-stack-guard")]
            {
                (*context).stack_guard = pmp_guard::napot(low);
            }
        }
    }
}

/// Split `mcause` into its interrupt flag and its cause code.
#[inline(always)]
pub const fn split_cause(mcause: usize) -> (bool, usize) {
    ((mcause >> 31) & 1 == 1, mcause & ((1 << 31) - 1))
}

/// Dispatch the standard external interrupt cause (11) to the kernel's
/// interrupt handler. The platform's trap handler takes the timer cause
/// (7) itself: it acknowledges the timer and calls `request_alarm`.
///
/// Chips that number their interrupt lines into the same cause space
/// cannot use this, and dispatch in their own `kernel_trap_handler`.
///
/// # Safety
/// Must be called from the trap handler, with interrupts disabled.
pub unsafe fn dispatch_standard_interrupt(code: usize) {
    use scars_khal::callbacks::KernelCallbacks;
    match code {
        11 => unsafe { RISCV32::kernel_interrupt_handler() },
        _ => RISCV32::on_exit(1),
    }
}

/// Dispatch the synchronous half of a trap: environment calls and
/// faults. The cause encoding here is architectural, so every chip
/// shares it.
///
/// A syscall runs with `mstatus.MIE` as its caller had it, which
/// `mstatus.MPIE` holds at trap entry: interrupts above the caller's
/// threshold preempt the syscall of a caller with interrupts enabled,
/// and none preempts that of a caller holding its local lock. Returns
/// with interrupts disabled.
///
/// # Safety
/// Must be called from the trap handler, with interrupts disabled.
pub unsafe fn dispatch_exception(mepc: usize, mtval: usize, code: usize) {
    use scars_khal::callbacks::KernelCallbacks;
    match code {
        // Environment call from U|S|M-mode
        8 | 9 | 11 => {
            let context = unsafe { &mut *CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst) };
            context.pc = mepc + 4;
            // A service-call request: the trap exit runs it.
            if context.gp_regs[14] == SERVICE_CALL_ECALL {
                return;
            }
            let preemptible = riscv::register::mstatus::read().mpie();
            if preemptible {
                // SAFETY: the trap handler's own nesting: `trap.S` saves
                // every trap that interrupts this one on the ISR stack.
                unsafe { riscv::register::mstatus::set_mie() };
            }
            let rval = unsafe {
                RISCV32::kernel_syscall_handler(
                    context.gp_regs[14], // a7
                    context.gp_regs[7],  // a0
                    context.gp_regs[8],  // a1
                    context.gp_regs[9],  // a2
                )
            };
            if preemptible {
                // SAFETY: returns the trap to its disabled state; the
                // trap exit restores the caller's from its context.
                unsafe { riscv::register::mstatus::clear_mie() };
            }
            // The syscall stub reads the return value from a0.
            context.gp_regs[7] = rval;
        }
        code => {
            let exception = RISCFault {
                kind: FaultKind::try_from(code).unwrap_or(FaultKind::Unknown),
                code,
                mepc,
                mtval,
            };
            // SAFETY: the RISC-V khals name `RISCFault` as their
            // `HardwareError`, and this trap handler is linked into a
            // kernel built with one of them.
            unsafe { RISCV32::kernel_exception_handler(&exception) };
        }
    }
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

/// A synchronous exception, with the trap CSRs the core latched.
#[derive(PartialEq, Eq, Copy, Clone, Fault)]
#[fault(domain = scars_fault::domain::RISCV_EXCEPTION)]
#[fault("RISC-V {kind:?}")]
pub struct RISCFault {
    /// The exception the core took; `Unknown` for a code this crate does
    /// not name.
    #[fault(number)]
    pub kind: FaultKind,
    /// The exception code of `mcause`.
    pub code: usize,
    /// `mepc`: the address of the instruction that took the exception.
    pub mepc: usize,
    /// `mtval`: the faulting address of an access or misaligned fault, the
    /// instruction of an illegal instruction, or 0.
    pub mtval: usize,
}

impl RISCFault {
    /// Writes the fault's trap CSRs through defmt.
    pub fn report(&self) {
        defmt::error!(
            "  {} at mepc {=usize:#010x}, mcause {=usize}, mtval {=usize:#010x}",
            self.kind,
            self.mepc,
            self.code,
            self.mtval
        );
    }
}

unsafe extern "C" {
    unsafe fn _start_first_thread(idle_context: *mut ()) -> !;

    /// Absolute symbol from the platform linker script: the interrupt
    /// threshold register, which `trap.S` saves into and restores from
    /// each thread context. Raw 0 is the unmasked threshold on every
    /// platform.
    static _int_threshold_addr: u32;
}

// The service call is work, not an interrupt: requested by a flag, and
// run by `run_service_call_at_trap_exit` as the outermost trap returns to
// a thread that admits it, or through an `ecall` from a thread that
// admits it. A thread admits it with its interrupts enabled and its
// threshold unmasked: the service call and the kernel alarm run at the
// lowest interrupt priority, which every other threshold masks. The
// requests, the admission checks and the run are all on one hart.

/// `a7` of the `ecall` that enters the trap only to run the requested
/// service call at its exit. Outside the kernel's syscall numbers.
const SERVICE_CALL_ECALL: usize = usize::MAX;

/// The service call is requested and has not run. Set by
/// `request_service_call` and `request_alarm`; cleared by
/// `run_service_call_at_trap_exit` before each run. `Relaxed`: written
/// and read on one hart, by the code a trap interrupts and by the trap.
static SERVICE_CALL_PENDING: AtomicBool = AtomicBool::new(false);

/// The alarm fired and the kernel alarm has not run. Set by
/// `request_alarm`; cleared by `run_service_call_at_trap_exit` before it
/// runs the alarm. `Relaxed`: as `SERVICE_CALL_PENDING`.
static ALARM_PENDING: AtomicBool = AtomicBool::new(false);

/// Whether the hart runs a thread: `trap.S` keeps the running thread's
/// context in `mscratch` outside a trap, and zero inside one and before
/// the first thread.
#[inline(always)]
fn in_thread() -> bool {
    riscv::register::mscratch::read() != 0
}

/// Whether the live interrupt threshold is the unmasked one.
#[inline(always)]
fn threshold_unmasked() -> bool {
    // SAFETY: the linker script places the symbol at the threshold
    // register, which reads have no effect on.
    unsafe { core::ptr::read_volatile(&raw const _int_threshold_addr) == 0 }
}

/// Request the kernel alarm, which the service call runs first. From the
/// platform's alarm trap, after it acknowledges the alarm at its source.
pub fn request_alarm() {
    ALARM_PENDING.store(true, Ordering::Relaxed);
    SERVICE_CALL_PENDING.store(true, Ordering::Relaxed);
}

/// Request the service call and run it now when the calling context
/// admits it; see `deliver_service_call`. Any context.
pub fn request_service_call() {
    SERVICE_CALL_PENDING.store(true, Ordering::Relaxed);
    deliver_service_call();
}

/// Run a requested service call now, through an `ecall`, when the
/// calling context admits it: a thread, with interrupts enabled and the
/// threshold unmasked. A trap runs it at its exit instead, and a thread
/// masking it runs it at the release of its local lock or threshold,
/// which call this after unmasking. Any context.
pub fn deliver_service_call() {
    if SERVICE_CALL_PENDING.load(Ordering::Relaxed)
        && in_thread()
        && riscv::register::mstatus::read().mie()
        && threshold_unmasked()
    {
        // SAFETY: an `ecall` from a thread enters the trap, which saves
        // and restores every register of the thread, and returns after
        // the instruction; the kernel's state it changes is shared
        // memory, which the asm does not claim to leave untouched.
        unsafe { asm!("ecall", in("a7") SERVICE_CALL_ECALL, options(nostack)) };
    }
}

/// Run the requested service call, and the kernel alarm with it, before
/// the trap returns. Called last by `kernel_trap_handler`, with
/// `outermost` from `trap.S`: a nested trap returns to a handler and
/// leaves the request to the outermost one. Runs while the thread the
/// trap returns to admits it, as its context records: interrupts enabled
/// (`mstatus.MPIE` saved at its trap entry) and the threshold unmasked.
/// A service call that switches threads makes the incoming thread's
/// context the one checked for the next run. Each run has `mstatus.MIE`
/// set, so external interrupts preempt it through `claim_interrupt`; a
/// request they make is run by the next pass. Bounded by the requests
/// made during the runs.
///
/// # Safety
/// From `kernel_trap_handler` alone, after its dispatch, with
/// interrupts disabled.
pub unsafe fn run_service_call_at_trap_exit(outermost: bool) {
    use scars_khal::callbacks::KernelCallbacks;
    if !outermost {
        return;
    }
    while SERVICE_CALL_PENDING.load(Ordering::Relaxed) {
        // SAFETY: an outermost trap returns to a thread, whose context is
        // the current one.
        let context = unsafe { &*CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst) };
        if context.mstatus & MSTATUS_MPIE == 0 || context.interrupt_threshold != 0 {
            break;
        }
        SERVICE_CALL_PENDING.store(false, Ordering::Relaxed);
        let alarm = ALARM_PENDING.swap(false, Ordering::Relaxed);
        // SAFETY: the trap handler's own nesting: `trap.S` saves every
        // trap that interrupts this one on the ISR stack.
        unsafe { riscv::register::mstatus::set_mie() };
        if alarm {
            unsafe { RISCV32::kernel_wakeup_handler() };
        }
        unsafe { RISCV32::kernel_service_call_handler() };
        // Interrupts stay disabled from here to `mret`, so the loop's
        // next check of `SERVICE_CALL_PENDING` sees every request made
        // before the trap returns.
        unsafe { riscv::register::mstatus::clear_mie() };
    }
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
    {
        if _exit_code == 0 {
            semihosting::process::exit(0);
        }

        // ARM reserves ADP_Stopped_ApplicationExit for a run that ended
        // without error, and a host classifies the run by that reason and
        // not by the subcode beside it. A failure reported through it is
        // read as a pass, so report one through a runtime-error reason.
        semihosting::sys::arm_compat::sys_exit_extended(
            semihosting::sys::arm_compat::ExitReason::ADP_Stopped_RunTimeErrorUnknown,
            _exit_code as usize,
        );

        // A host without SYS_EXIT_EXTENDED returns from the call above.
        // `process::exit` then falls back to plain SYS_EXIT, which it
        // already reports with a runtime-error reason for a non-zero code.
        semihosting::process::exit(_exit_code);
    }

    // Abort by disabling interrupts and then waiting for an interrupt
    #[cfg(not(feature = "semihosting"))]
    {
        riscv::interrupt::disable();
        loop {
            riscv::asm::wfi();
        }
    }
}

/// Print `report` through defmt, with an exception's trap CSRs, then end
/// the run with the exit code of the fault's code.
pub fn on_fault<H: CoreController<HardwareError = RISCFault>>(report: &FaultReport<'_, H>) -> ! {
    report_fault(report);
    on_exit(report.error.code().exit_code())
}

/// Print `report` through defmt, with an exception's trap CSRs. The
/// report half of `on_fault`, for a platform that exits through its own
/// `on_exit`.
pub fn report_fault<H: CoreController<HardwareError = RISCFault>>(report: &FaultReport<'_, H>) {
    scars_khal::fault::report(report);
    if let Some(fault) = report.hardware {
        fault.report();
    }
}

#[unsafe(no_mangle)]
static CURRENT_THREAD_CONTEXT: AtomicPtr<RISCVTrapFrame> = AtomicPtr::new(core::ptr::null_mut());

impl CoreController for RISCV32 {
    type StackMemory<const SIZE: usize> = StackMemory<SIZE>;
    const STACK_GUARD_SIZE: Option<usize> = STACK_GUARD_SIZE;
    /// `Context::init` writes the initial state into the context and
    /// nothing to the stack.
    const MIN_STACK_SIZE: usize = 0;
    type Context = RISCVTrapFrame;
    type HardwareError = RISCFault;
    /// The service call runs as the outermost trap returns, with
    /// interrupts enabled and the threshold unmasked: every interrupt
    /// preempts it.
    const SERVICE_CALL_PRIORITY: Option<u8> = None;

    const NUM_CORES: usize = 1;

    #[inline(always)]
    fn current_core_id() -> u8 {
        0
    }

    #[inline(always)]
    fn pend_service_call_on(_core: u8) {
        Self::pend_service_call()
    }

    unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
        #[cfg(feature = "pmp-stack-guard")]
        // SAFETY: the caller's contract: `idle_context` is initialized,
        // and the hart runs no thread. A khal enables `pmp-stack-guard`
        // on a hart whose entries 0 to 2 are unlocked and unused, with a
        // linker script that reserves the ISR stack's guard.
        unsafe {
            pmp_guard::enable((*idle_context).stack_guard);
        }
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
    fn on_fault(report: &FaultReport<'_, Self>) -> ! {
        crate::on_fault(report)
    }

    #[inline(always)]
    fn on_idle() {
        riscv::asm::wfi();
    }

    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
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
        CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst)
    }

    unsafe fn set_current_thread_context(context: *const Self::Context) {
        CURRENT_THREAD_CONTEXT.store(context as *mut _, Ordering::SeqCst);
    }

    /// Request the service call, which runs at the exit of the outermost
    /// trap, or through an `ecall` from a thread that admits it; see
    /// `request_service_call`.
    fn pend_service_call() {
        request_service_call()
    }

    /// The run of a requested service call clears its request.
    fn clear_service_call() {}
}
