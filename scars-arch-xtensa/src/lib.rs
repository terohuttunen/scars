//! Xtensa LX7 support for the kernel, as the ESP32-S3 configures the
//! core: windowed registers with 64 address registers, the single
//! precision FPU, interrupt levels 1 to 3 below EXCMLEVEL, and the
//! level-1 software interrupt on CPU line 7.
//!
//! Every trap the kernel takes saves the interrupted context into an
//! `XtensaTrapFrame` and spills the other register windows to their
//! stacks (`vectors.S`); a thread switched out is its frame and its
//! stack. `PS.INTLEVEL` carries both the interrupt threshold and the
//! local lock: interrupt priority `p` runs at level `p + 1`, a threshold
//! `Some(t)` is INTLEVEL `t + 1` and `None` is 0, and the local lock
//! raises INTLEVEL to [`LOCK_LEVEL`]. PS is part of the frame, so the
//! threshold follows each context across traps and switches.
//!
//! The service call is work run as the outermost trap returns to a
//! thread at INTLEVEL 0; a request from a thread pends the level-1
//! software interrupt, which traps once the thread's INTLEVEL drops to
//! 0. State is per core, indexed by [`core_id`], and touched by its own
//! core alone.
#![no_std]
#![feature(asm_experimental_arch)]

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use scars_fault::Fault;
use scars_khal::*;

global_asm!(include_str!("vectors.S"));

/// The cores the per-core state covers.
pub const MAX_CORES: usize = 2;

/// The memory of a thread stack, the Xtensa core's
/// `CoreController::StackMemory`: `SIZE` bytes aligned to 16, the
/// alignment of the windowed ABI's stack pointer.
#[repr(C, align(16))]
pub struct StackMemory<const SIZE: usize>([u8; SIZE]);

/// `PS.INTLEVEL`.
pub const PS_INTLEVEL_MASK: u32 = 0xF;
/// `PS.EXCM`: masks the interrupts of levels 1 to 3 and window
/// exceptions.
pub const PS_EXCM: u32 = 1 << 4;
/// `PS.UM`: level-1 interrupts and exceptions enter through the user
/// exception vector.
pub const PS_UM: u32 = 1 << 5;
/// `PS.WOE`: window overflow and underflow exceptions enabled.
pub const PS_WOE: u32 = 1 << 18;

/// The INTLEVEL the local lock raises PS to. It masks every level an
/// interrupt priority maps to, and stays below the debug level, 6, so a
/// debugger halts the core inside the lock. Above the INTLEVEL of the
/// highest threshold, 3, so [`interrupt_status`] tells the lock from a
/// threshold.
pub const LOCK_LEVEL: u32 = 5;

/// The CPU line of the level-1 software interrupt, which delivers the
/// service call to a thread.
pub const SOFTWARE_LINE: u32 = 7;

/// `EXCCAUSE` of the `syscall` instruction.
const SYSCALL_CAUSE: u32 = 1;

/// `EXCCAUSE` of a level-1 interrupt.
pub const LEVEL1_INTERRUPT_CAUSE: u32 = 4;

/// The INTLEVEL interrupt priority `priority` runs at.
#[inline(always)]
pub const fn priority_level(priority: u8) -> u32 {
    priority as u32 + 1
}

/// The calling core's index: bit 13 of `PRID`, 0 on the PRO CPU and 1 on
/// the APP CPU.
#[inline(always)]
pub fn core_id() -> usize {
    let prid: u32;
    // SAFETY: reads a read-only special register.
    unsafe { asm!("rsr {0}, prid", out(reg) prid, options(nomem, nostack, preserves_flags)) };
    ((prid >> 13) & 1) as usize
}

/// The frame `THREADPTR` holds: the running thread's outside a trap,
/// null inside one and before the first thread.
#[inline(always)]
fn threadptr() -> *const XtensaTrapFrame {
    let value: usize;
    // SAFETY: reads the core's own user register.
    unsafe { asm!("rur {0}, threadptr", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value as *const XtensaTrapFrame
}

/// Whether the core runs a thread, outside a trap.
#[inline(always)]
pub fn in_thread() -> bool {
    !threadptr().is_null()
}

#[inline(always)]
fn read_ps() -> u32 {
    let ps: u32;
    // SAFETY: reads PS; changes no state.
    unsafe { asm!("rsr {0}, ps", out(reg) ps, options(nomem, nostack, preserves_flags)) };
    ps
}

/// The calling core's `PS.INTLEVEL`.
#[inline(always)]
pub fn intlevel() -> u32 {
    read_ps() & PS_INTLEVEL_MASK
}

/// Raise `PS.INTLEVEL` to [`LOCK_LEVEL`] and return the level before.
/// The raw operation under `acquire_local_lock`, which counts the
/// nesting.
#[inline(always)]
pub fn mask_interrupts() -> u32 {
    let ps: u32;
    // SAFETY: `rsil` raises INTLEVEL and returns the PS before; the
    // masking orders the memory accesses around it, which the asm does
    // not claim to leave untouched.
    unsafe { asm!("rsil {0}, {level}", out(reg) ps, level = const LOCK_LEVEL, options(nostack)) };
    ps & PS_INTLEVEL_MASK
}

/// Set `PS.INTLEVEL` to `level`, the value a `mask_interrupts` returned
/// or one a threshold maps to. Interrupts stay masked across the
/// read-modify-write of PS, and `rsync` makes the new level take effect
/// ahead of the next instruction: a software interrupt pended under the
/// old level and above the new one is taken there.
#[inline(always)]
pub fn restore_interrupts(level: u32) {
    // SAFETY: changes INTLEVEL alone; as `mask_interrupts` for memory.
    unsafe {
        asm!(
            "rsil {ps}, {lock}",
            "and {ps}, {ps}, {keep}",
            "or {ps}, {ps}, {level}",
            "wsr {ps}, ps",
            "rsync",
            ps = out(reg) _,
            keep = in(reg) !PS_INTLEVEL_MASK,
            level = in(reg) level & PS_INTLEVEL_MASK,
            lock = const LOCK_LEVEL,
            options(nostack),
        )
    };
}

/// Whether the local lock leaves interrupts unmasked: INTLEVEL below
/// [`LOCK_LEVEL`].
#[inline(always)]
pub fn interrupt_status() -> bool {
    intlevel() < LOCK_LEVEL
}

/// Take the local lock: raise INTLEVEL to [`LOCK_LEVEL`] and count the
/// nesting in `depth`; the outermost acquisition saves the INTLEVEL
/// before in `saved`. `depth` and `saved` are the calling core's own,
/// read and written by it alone with interrupts masked, so `Relaxed`
/// loads and stores suffice.
///
/// # Safety
/// The caller pairs the call with one later `release_local_lock` on the
/// same core over the same `depth` and `saved`.
#[inline(always)]
pub unsafe fn acquire_local_lock(depth: &AtomicU32, saved: &AtomicU32) {
    let level = mask_interrupts();
    let nesting = depth.load(Ordering::Relaxed);
    if nesting == 0 {
        saved.store(level, Ordering::Relaxed);
    }
    depth.store(nesting + 1, Ordering::Relaxed);
}

/// Release one acquisition of the local lock counted in `depth`; the last
/// restores the INTLEVEL in `saved`. Panics when the lock is not held.
///
/// # Safety
/// Pairs with an earlier `acquire_local_lock` on the same core over the
/// same `depth` and `saved` that no other release has paired with.
#[inline(always)]
pub unsafe fn release_local_lock(depth: &AtomicU32, saved: &AtomicU32) {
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

/// The threshold the INTLEVEL `level` carries: `None` for 0, `Some(t)`
/// for `t + 1`.
#[inline(always)]
pub const fn threshold_of_level(level: u32) -> Option<u8> {
    match level {
        0 => None,
        level => Some((level - 1) as u8),
    }
}

/// The INTLEVEL that carries `threshold`.
#[inline(always)]
pub const fn level_of_threshold(threshold: Option<u8>) -> u32 {
    match threshold {
        Some(threshold) => priority_level(threshold),
        None => 0,
    }
}

/// The interrupt threshold of the calling core, as
/// `InterruptController::get_interrupt_threshold` takes it: the INTLEVEL
/// `release_local_lock` restores while the lock is held, and PS's
/// otherwise.
#[inline(always)]
pub fn get_interrupt_threshold(depth: &AtomicU32, saved: &AtomicU32) -> Option<u8> {
    // Relaxed: the calling core's own state; a trap that nests between
    // the loads returns with both as they were.
    let level = if depth.load(Ordering::Relaxed) != 0 {
        saved.load(Ordering::Relaxed)
    } else {
        intlevel()
    };
    threshold_of_level(level)
}

/// Set the interrupt threshold of the calling core: into `saved` while
/// the local lock counted in `depth` is held, which its release
/// restores, and into PS otherwise. Lowering PS to 0 takes a pending
/// service call there.
#[inline(always)]
pub fn set_interrupt_threshold(threshold: Option<u8>, depth: &AtomicU32, saved: &AtomicU32) {
    let level = level_of_threshold(threshold);
    let masked = mask_interrupts();
    // Relaxed: as in `get_interrupt_threshold`; interrupts are masked.
    if depth.load(Ordering::Relaxed) != 0 {
        saved.store(level, Ordering::Relaxed);
        restore_interrupts(masked);
    } else {
        restore_interrupts(level);
    }
}

/// The raw interrupt lines pending on the calling core (`INTERRUPT`).
#[inline(always)]
pub fn pending_lines() -> u32 {
    let lines: u32;
    // SAFETY: reads the core's interrupt status; changes no state.
    unsafe { asm!("rsr {0}, interrupt", out(reg) lines, options(nomem, nostack, preserves_flags)) };
    lines
}

/// The interrupt lines enabled on the calling core (`INTENABLE`).
#[inline(always)]
pub fn enabled_lines() -> u32 {
    let lines: u32;
    // SAFETY: reads the core's interrupt enables; changes no state.
    unsafe { asm!("rsr {0}, intenable", out(reg) lines, options(nomem, nostack, preserves_flags)) };
    lines
}

/// Write the interrupt lines enabled on the calling core (`INTENABLE`).
///
/// # Safety
/// `lines` enables no line whose interrupt the kernel does not dispatch.
#[inline(always)]
pub unsafe fn set_enabled_lines(lines: u32) {
    // SAFETY: the caller's contract.
    unsafe { asm!("wsr {0}, intenable", "rsync", in(reg) lines, options(nostack)) };
}

/// Pend the software interrupt lines in `lines` (`INTSET`).
#[inline(always)]
fn set_software_lines(lines: u32) {
    // SAFETY: pends a software interrupt, which the trap handler
    // dispatches.
    unsafe { asm!("wsr {0}, intset", "rsync", in(reg) lines, options(nostack)) };
}

/// Clear the pending software or edge-triggered interrupt lines in
/// `lines` (`INTCLEAR`).
#[inline(always)]
pub fn clear_lines(lines: u32) {
    // SAFETY: drops pending interrupts; changes no other state.
    unsafe { asm!("wsr {0}, intclear", "rsync", in(reg) lines, options(nostack)) };
}

/// Wait for an interrupt with INTLEVEL 0 (`waiti 0`); the core resumes
/// once the interrupt's trap returns.
#[inline(always)]
pub fn wait_for_interrupt() {
    // SAFETY: lowers INTLEVEL to 0 and waits; a trap saves and restores
    // the context around it.
    unsafe { asm!("waiti 0", options(nostack)) };
}

/// Whether a debugger holds the core's on-chip debug enabled
/// (`DCR.EnableOCD`, read through its `DCRSET` view at ERI address
/// `0x10200C`): a `break` then halts the core for the debugger, which
/// services semihosting, where it otherwise raises a debug exception.
pub fn debugger_attached() -> bool {
    let dcr: u32;
    // SAFETY: reads a debug register; changes no state.
    unsafe {
        asm!("rer {0}, {1}", out(reg) dcr, in(reg) 0x0010_200Cu32, options(nomem, nostack, preserves_flags))
    };
    dcr & 1 != 0
}

/// The context of an Xtensa thread, and the record a trap saves of the
/// code it interrupted: the current window's address registers, the
/// special registers code changes, and the FPU state. A thread's other
/// register windows are on its stack. `vectors.S` reads and writes it at
/// the offsets its `F_*` symbols name.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct XtensaTrapFrame {
    /// `a0` to `a15` of the window the code ran in.
    pub a: [u32; 16],
    /// The address the code resumes at.
    pub pc: u32,
    /// PS the code runs with, `EXCM` clear.
    pub ps: u32,
    pub sar: u32,
    pub lbeg: u32,
    pub lend: u32,
    pub lcount: u32,
    pub scompare1: u32,
    /// The boolean registers.
    pub br: u32,
    pub fcr: u32,
    pub fsr: u32,
    pub f: [u32; 16],
    /// `EXCCAUSE` of a level-1 trap; 0 for a level-2 or level-3 one.
    pub exccause: u32,
    /// `EXCVADDR` of a level-1 trap; 0 for a level-2 or level-3 one.
    pub excvaddr: u32,
}

const _: () = assert!(core::mem::size_of::<XtensaTrapFrame>() == 176);

unsafe extern "C" {
    fn _scars_thread_start();
    fn _scars_start_first_thread(frame: *mut XtensaTrapFrame) -> !;
}

impl ContextInfo for XtensaTrapFrame {
    fn stack_top_ptr(&self) -> *const u8 {
        self.a[1] as *const u8
    }

    /// The `pc` the trap that switched the thread out saved, or `init`
    /// set.
    unsafe fn saved_pc(&self) -> Option<usize> {
        Some(self.pc as usize)
    }

    /// The thread starts in `_scars_thread_start` with INTLEVEL 0, which
    /// calls `main_fn(argument)` on the stack whose top is `stack_ptr`.
    unsafe fn init(
        _name: &'static str,
        main_fn: *const (),
        argument: Option<*const u8>,
        stack_ptr: *const u8,
        _stack_size: usize,
        context: *mut Self,
    ) {
        let mut a = [0u32; 16];
        a[1] = stack_ptr as u32;
        a[2] = main_fn as u32;
        a[3] = argument.map(|a| a as u32).unwrap_or(0);
        // SAFETY: the caller's contract: `context` is the thread's
        // context, which nothing else accesses during `init`.
        unsafe {
            context.write(XtensaTrapFrame {
                a,
                pc: _scars_thread_start as *const () as u32,
                ps: PS_UM | PS_WOE,
                sar: 0,
                lbeg: 0,
                lend: 0,
                lcount: 0,
                scompare1: 0,
                br: 0,
                fcr: 0,
                fsr: 0,
                f: [0; 16],
                exccause: 0,
                excvaddr: 0,
            })
        };
    }
}

/// The frame of each core's running thread, which the outermost trap
/// exit resumes; `vectors.S` reads it. Written by
/// `set_current_thread_context` on its own core, under the kernel's
/// switch, and read by that core.
#[unsafe(no_mangle)]
static CURRENT_THREAD_CONTEXT: [AtomicPtr<XtensaTrapFrame>; MAX_CORES] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CORES];

/// The core's local-lock nesting, counted by `acquire_local_lock` and
/// `release_local_lock`. The boot of each core holds one acquisition,
/// which `start_first_thread` drops: interrupts stay masked from reset
/// to the first thread, whatever threshold the kernel's initialization
/// sets meanwhile.
pub static LOCAL_LOCK_DEPTH: [AtomicU32; MAX_CORES] = [const { AtomicU32::new(1) }; MAX_CORES];

/// The INTLEVEL the outermost `acquire_local_lock` of each core found,
/// which its last release restores; 0, the unmasked level, for the
/// boot's acquisition.
pub static LOCAL_LOCK_SAVED: [AtomicU32; MAX_CORES] = [const { AtomicU32::new(0) }; MAX_CORES];

/// The service call of the core is requested and has not run. Set by
/// `request_service_call` and `request_alarm`; cleared by
/// `run_service_call_at_trap_exit` before each run. `Relaxed`: written
/// and read on one core, by the code a trap interrupts and by the trap.
static SERVICE_CALL_PENDING: [AtomicBool; MAX_CORES] =
    [const { AtomicBool::new(false) }; MAX_CORES];

/// The alarm of the core fired and the kernel alarm has not run. Set by
/// `request_alarm`; cleared by `run_service_call_at_trap_exit` before it
/// runs the alarm. `Relaxed`: as `SERVICE_CALL_PENDING`.
static ALARM_PENDING: [AtomicBool; MAX_CORES] = [const { AtomicBool::new(false) }; MAX_CORES];

/// Request the kernel alarm, which the service call runs first. From the
/// platform's alarm trap, after it acknowledges the alarm at its source.
pub fn request_alarm() {
    let core = core_id();
    ALARM_PENDING[core].store(true, Ordering::Relaxed);
    SERVICE_CALL_PENDING[core].store(true, Ordering::Relaxed);
}

/// Request the service call. From a thread, it pends the software
/// interrupt, which traps once the thread runs at INTLEVEL 0, and the
/// trap's exit runs the service call; inside a trap, the exit of the
/// outermost trap runs it. Any context.
pub fn request_service_call() {
    SERVICE_CALL_PENDING[core_id()].store(true, Ordering::Relaxed);
    if in_thread() {
        set_software_lines(1 << SOFTWARE_LINE);
    }
}

/// Run the requested service call, and the kernel alarm with it, before
/// the trap returns. Called last by `kernel_trap_handler`, with
/// `outermost` from `vectors.S`: a nested trap returns to a trap and
/// leaves the request to the outermost one. Runs while the thread the
/// trap returns to has INTLEVEL 0 in its frame; a thread at a higher
/// level gets the software interrupt pended, which traps once it lowers
/// INTLEVEL to 0. A service call that switches threads makes the
/// incoming thread's frame the one checked for the next run. Each run
/// has INTLEVEL 0, so every interrupt preempts it; a request one makes
/// is run by the next pass. Bounded by the requests made during the
/// runs.
///
/// # Safety
/// From `kernel_trap_handler` alone, after its dispatch.
pub unsafe fn run_service_call_at_trap_exit(outermost: bool) {
    use scars_khal::callbacks::KernelCallbacks;
    if !outermost {
        return;
    }
    let core = core_id();
    // Masked from the first check to the trap's return, so the check sees
    // every request made before the trap returns.
    mask_interrupts();
    while SERVICE_CALL_PENDING[core].load(Ordering::Relaxed) {
        // SAFETY: an outermost trap returns to a thread, whose frame is
        // the current one.
        let frame = unsafe { &*CURRENT_THREAD_CONTEXT[core].load(Ordering::Relaxed) };
        if frame.ps & PS_INTLEVEL_MASK != 0 {
            set_software_lines(1 << SOFTWARE_LINE);
            break;
        }
        SERVICE_CALL_PENDING[core].store(false, Ordering::Relaxed);
        let alarm = ALARM_PENDING[core].swap(false, Ordering::Relaxed);
        // The run consumes a pending software interrupt's request.
        clear_lines(1 << SOFTWARE_LINE);
        restore_interrupts(0);
        if alarm {
            // SAFETY: the service call's context, below every interrupt.
            unsafe { Xtensa::kernel_wakeup_handler() };
        }
        // SAFETY: as for the alarm.
        unsafe { Xtensa::kernel_service_call_handler() };
        mask_interrupts();
    }
}

/// Dispatch the synchronous half of a level-1 trap: a `syscall`, or a
/// fault. `cause` is the frame's `EXCCAUSE`, not a level-1 interrupt's.
///
/// A syscall runs at the INTLEVEL of its caller: interrupts above the
/// caller's threshold preempt it, and none preempts that of a caller
/// holding its local lock. It reads its id from the caller's `a2` and
/// arguments from `a3` to `a5`, and returns its value in `a2`. Returns
/// with INTLEVEL 1, the level the trap entered at.
///
/// # Safety
/// From the trap handler alone, with `frame` the frame of the trap.
pub unsafe fn dispatch_exception(frame: &mut XtensaTrapFrame, cause: u32) {
    use scars_khal::callbacks::KernelCallbacks;
    if cause == SYSCALL_CAUSE {
        // `syscall` is three bytes; the caller resumes after it.
        frame.pc += 3;
        restore_interrupts(frame.ps & PS_INTLEVEL_MASK);
        // SAFETY: the syscall stub's registers carry the id and arguments
        // the kernel's handler takes.
        let rval = unsafe {
            Xtensa::kernel_syscall_handler(
                frame.a[2] as usize,
                frame.a[3] as usize,
                frame.a[4] as usize,
                frame.a[5] as usize,
            )
        };
        restore_interrupts(1);
        frame.a[2] = rval as u32;
    } else {
        let fault = XtensaFault {
            cause: ExceptionCause::from_code(cause),
            code: cause,
            pc: frame.pc,
            excvaddr: frame.excvaddr,
            ps: frame.ps,
        };
        // SAFETY: the Xtensa khals name `XtensaFault` as their
        // `HardwareError`, and this trap handler is linked into a kernel
        // built with one of them.
        unsafe { Xtensa::kernel_exception_handler(&fault) };
    }
}

/// The exceptions of `EXCCAUSE` the kernel reports as faults.
#[derive(PartialEq, Eq, Copy, Clone, Debug, defmt::Format)]
pub enum ExceptionCause {
    IllegalInstruction = 0,
    InstructionFetchError = 2,
    LoadStoreError = 3,
    IntegerDivideByZero = 6,
    Privileged = 8,
    LoadStoreAlignment = 9,
    InstrPifDataError = 12,
    LoadStorePifDataError = 13,
    InstrPifAddrError = 14,
    LoadStorePifAddrError = 15,
    InstFetchProhibited = 20,
    LoadProhibited = 28,
    StoreProhibited = 29,
    Coprocessor0Disabled = 32,
    Unknown = 255,
}

impl ExceptionCause {
    fn from_code(code: u32) -> ExceptionCause {
        match code {
            0 => ExceptionCause::IllegalInstruction,
            2 => ExceptionCause::InstructionFetchError,
            3 => ExceptionCause::LoadStoreError,
            6 => ExceptionCause::IntegerDivideByZero,
            8 => ExceptionCause::Privileged,
            9 => ExceptionCause::LoadStoreAlignment,
            12 => ExceptionCause::InstrPifDataError,
            13 => ExceptionCause::LoadStorePifDataError,
            14 => ExceptionCause::InstrPifAddrError,
            15 => ExceptionCause::LoadStorePifAddrError,
            20 => ExceptionCause::InstFetchProhibited,
            28 => ExceptionCause::LoadProhibited,
            29 => ExceptionCause::StoreProhibited,
            32 => ExceptionCause::Coprocessor0Disabled,
            _ => ExceptionCause::Unknown,
        }
    }
}

/// A synchronous exception, with the registers the core latched.
#[derive(PartialEq, Eq, Copy, Clone, Fault)]
#[fault(domain = scars_fault::domain::XTENSA_EXCEPTION)]
#[fault("Xtensa {cause:?}")]
pub struct XtensaFault {
    /// The exception the core took; `Unknown` for a code this crate does
    /// not name.
    pub cause: ExceptionCause,
    /// `EXCCAUSE`.
    #[fault(number)]
    pub code: u32,
    /// The address of the instruction that took the exception.
    pub pc: u32,
    /// `EXCVADDR`: the address a memory access faulted on.
    pub excvaddr: u32,
    /// PS of the faulting code.
    pub ps: u32,
}

impl XtensaFault {
    /// Writes the fault's registers through defmt.
    pub fn report(&self) {
        defmt::error!(
            "  {} at pc {=u32:#010x}, exccause {=u32}, excvaddr {=u32:#010x}, ps {=u32:#010x}",
            self.cause,
            self.pc,
            self.code,
            self.excvaddr,
            self.ps
        );
    }
}

/// Print `report` through defmt, with an exception's registers. The
/// report half of a khal's `on_fault`, which exits through its own
/// `on_exit`.
pub fn report_fault<H: CoreController<HardwareError = XtensaFault>>(report: &FaultReport<'_, H>) {
    scars_khal::fault::report(report);
    if let Some(fault) = report.hardware {
        fault.report();
    }
}

/// Report `exit_code` through semihosting, which a debugger services.
/// The caller checks `debugger_attached`: without a debugger the
/// semihosting `break` raises a debug exception, whose vector parks the
/// core.
pub fn semihosting_exit(_exit_code: i32) -> ! {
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

    #[cfg(not(feature = "semihosting"))]
    park()
}

/// Mask every interrupt and wait forever.
pub fn park() -> ! {
    mask_interrupts();
    loop {
        core::hint::spin_loop();
    }
}

/// The landing of a thread whose main function returned.
#[unsafe(no_mangle)]
extern "C" fn _scars_thread_returned() -> ! {
    <Xtensa as CoreController>::on_abort()
}

/// The Xtensa core: the parts of the kernel's core controller that do
/// not depend on the chip.
pub struct Xtensa {}

impl CoreController for Xtensa {
    type StackMemory<const SIZE: usize> = StackMemory<SIZE>;
    /// `Context::init` writes the initial state into the context and
    /// nothing to the stack.
    const MIN_STACK_SIZE: usize = 0;
    type Context = XtensaTrapFrame;
    type HardwareError = XtensaFault;
    /// The service call runs as the outermost trap returns, at INTLEVEL
    /// 0: every interrupt preempts it.
    const SERVICE_CALL_PRIORITY: Option<u8> = None;

    const NUM_CORES: usize = 1;

    #[inline(always)]
    fn current_core_id() -> u8 {
        core_id() as u8
    }

    #[inline(always)]
    fn pend_service_call_on(_core: u8) {
        request_service_call()
    }

    /// Install `idle_context` as the core's running thread, drop the
    /// boot's acquisition of the local lock, and start the thread.
    unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
        let core = core_id();
        CURRENT_THREAD_CONTEXT[core].store(idle_context, Ordering::Relaxed);
        // Relaxed: the core's own count. The thread starts with its
        // frame's INTLEVEL, which `_scars_start_first_thread` loads into
        // PS.
        LOCAL_LOCK_DEPTH[core].store(0, Ordering::Relaxed);
        // SAFETY: the caller's contract: the idle thread's frame,
        // initialized and valid for the rest of the program.
        unsafe { _scars_start_first_thread(idle_context) }
    }

    fn on_abort() -> ! {
        Self::on_exit(134)
    }

    /// Reports the exit through semihosting while a debugger is attached;
    /// parks the core otherwise.
    fn on_exit(exit_code: i32) -> ! {
        if debugger_attached() {
            semihosting_exit(exit_code)
        }
        park()
    }

    fn on_fault(report: &FaultReport<'_, Self>) -> ! {
        report_fault(report);
        Self::on_exit(report.error.code().exit_code())
    }

    fn on_idle() {
        wait_for_interrupt();
    }

    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        let rval: usize;
        // SAFETY: the trap saves and restores every register of the
        // caller around the kernel's handler, which returns its value in
        // a2; the kernel's state it changes is shared memory, which the
        // asm does not claim to leave untouched.
        unsafe {
            asm!(
                "syscall",
                inout("a2") id => rval,
                in("a3") arg0,
                in("a4") arg1,
                in("a5") arg2,
                options(nostack)
            );
        }
        rval
    }

    fn current_thread_context() -> *const Self::Context {
        CURRENT_THREAD_CONTEXT[core_id()].load(Ordering::Relaxed)
    }

    unsafe fn set_current_thread_context(context: *const Self::Context) {
        CURRENT_THREAD_CONTEXT[core_id()].store(context as *mut _, Ordering::Relaxed);
    }

    /// Request the service call; see `request_service_call`.
    fn pend_service_call() {
        request_service_call()
    }

    /// The run of a requested service call clears its request.
    fn clear_service_call() {}
}
