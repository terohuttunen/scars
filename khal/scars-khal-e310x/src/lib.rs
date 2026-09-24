#![no_std]
#![feature(sync_unsafe_cell)]
#![feature(linkage)]
use const_env::from_env;
use core::arch::global_asm;
use core::cell::SyncUnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32};
use defmt_semihosting as _;
use riscv::register::mstatus;
use scars_arch_riscv::RISCV32;
use scars_khal::*;
#[cfg(feature = "semihosting")]
pub use semihosting::{print as printk, println as printkln};

global_asm!(include_str!("start.S"));

// Re-export the PAC at crate root
pub use e310x as pac;

// Static HAL instance
static HAL: SyncUnsafeCell<MaybeUninit<E310x>> = SyncUnsafeCell::new(MaybeUninit::uninit());

pub struct E310x {
    clint: e310x::CLINT,
    plic: e310x::PLIC,
}

impl HardwareAbstractionLayer for E310x {
    const NAME: &'static str = "e310x (RISCV32)";

    fn instance() -> &'static Self {
        unsafe { (&*HAL.get()).assume_init_ref() }
    }

    unsafe fn init(hal: *mut Self) {
        unsafe {
            let e310x::Peripherals { PLIC, CLINT, .. } = e310x::Peripherals::steal();
            *hal = E310x {
                clint: CLINT,
                plic: PLIC,
            };

            // Enable external interrupts in PLIC
            riscv::register::mie::set_mext();
            // Enable the machine timer interrupt for alarm wakeups
            riscv::register::mie::set_mtimer();
        }
    }
}

#[from_env]
const MTIME_FREQ_HZ: u64 = 10_000_000;
pub const TIMER_FREQ_HZ: u64 = MTIME_FREQ_HZ;

pub struct InterruptClaim {
    interrupt_number: u16,
    restore_threshold: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number
    }
}

impl InterruptController for E310x {
    const MAX_INTERRUPT_PRIORITY: usize = 7;
    const MAX_INTERRUPT_NUMBER: usize = 52;
    type InterruptClaim = InterruptClaim;

    #[inline(always)]
    fn get_interrupt_priority(interrupt_number: u16) -> u8 {
        Self::instance().plic.priority[interrupt_number as usize]
            .read()
            .bits() as u8
    }

    #[inline(always)]
    fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let previous_priority = Self::instance().plic.priority[interrupt_number as usize]
            .read()
            .bits() as u8;
        Self::instance().plic.priority[interrupt_number as usize]
            .write(|w| unsafe { w.bits(prio as u32) });
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
        previous_priority
    }

    /// The scars-khal threshold convention reserves
    /// `MAX_INTERRUPT_PRIORITY` as the "no masking" sentinel (matches
    /// ARM `BASEPRI = 0`). PLIC, however, masks priorities `<=
    /// PLIC.threshold` directly — `PLIC.threshold = MAX` would mask
    /// everything. Convert at the boundary: scars `MAX` maps to PLIC
    /// `0` (no masking, because no real IRQ is at priority 0 — PLIC
    /// reserves priority 0 for "disabled"); other values pass
    /// through unchanged.
    #[inline(always)]
    fn get_interrupt_threshold() -> u8 {
        let plic = Self::instance().plic.threshold.read().bits() as u8;
        if plic == 0 {
            Self::MAX_INTERRUPT_PRIORITY as u8
        } else {
            plic
        }
    }

    #[inline(always)]
    fn set_interrupt_threshold(threshold: u8) {
        let plic_threshold = if threshold as usize >= Self::MAX_INTERRUPT_PRIORITY {
            0
        } else {
            threshold
        };
        Self::instance()
            .plic
            .threshold
            .write(|w| unsafe { w.bits(plic_threshold as u32) });
    }

    fn claim_interrupt() -> Self::InterruptClaim {
        let interrupt_number = Self::instance().plic.claim.read().bits() as u16;
        let restore_threshold = Self::get_interrupt_threshold();
        let interrupt_prio = Self::get_interrupt_priority(interrupt_number as u16);
        Self::set_interrupt_threshold(interrupt_prio);
        // The trap entry cleared `mstatus.MIE`; setting it lets a
        // higher-priority interrupt preempt the handler. The local lock
        // is not held: the interrupted context had interrupts enabled.
        unsafe { mstatus::set_mie() };
        InterruptClaim {
            interrupt_number,
            restore_threshold,
        }
    }

    fn complete_interrupt(claim: Self::InterruptClaim) {
        // `claim_interrupt` set `mstatus.MIE` for nesting; the trap exit
        // runs with it clear, and its `mret` restores the interrupted
        // context's state.
        unsafe { mstatus::clear_mie() };
        Self::set_interrupt_threshold(claim.restore_threshold);
        Self::instance()
            .plic
            .claim
            .write(|w| unsafe { w.bits(claim.interrupt_number as u32) })
    }

    fn enable_interrupt(interrupt_number: u16) {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let enable_index = interrupt_number as usize / 32;
        let mut bits = Self::instance().plic.enable[enable_index].read().bits();
        bits |= 1 << (interrupt_number % 32);
        Self::instance().plic.enable[enable_index].write(|w| unsafe { w.bits(bits) });
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }

    fn disable_interrupt(interrupt_number: u16) {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let enable_index = interrupt_number as usize / 32;
        let mut bits = Self::instance().plic.enable[enable_index].read().bits();
        bits &= !(1 << (interrupt_number % 32));
        Self::instance().plic.enable[enable_index].write(|w| unsafe { w.bits(bits) });
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() }
    }

    #[inline(always)]
    fn interrupt_status() -> bool {
        let mstatus = riscv::register::mstatus::read();
        mstatus.mie()
    }

    #[inline(always)]
    unsafe fn acquire_local_lock() {
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe { scars_arch_riscv::acquire_local_lock(&LOCAL_LOCK_DEPTH, &LOCAL_LOCK_SAVED) }
    }

    #[inline(always)]
    unsafe fn release_local_lock() {
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe { scars_arch_riscv::release_local_lock(&LOCAL_LOCK_DEPTH, &LOCAL_LOCK_SAVED) }
    }
}

/// Local-lock nesting of the hart, counted by `acquire_local_lock` and
/// `release_local_lock`.
static LOCAL_LOCK_DEPTH: AtomicU32 = AtomicU32::new(0);

/// Whether interrupts were enabled at the outermost `acquire_local_lock`.
static LOCAL_LOCK_SAVED: AtomicBool = AtomicBool::new(false);

scars_khal::critical_section_impl!(E310x);
scars_khal::idle_thread_hooks!(E310x; 0);

impl AlarmClockController for E310x {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;

    #[inline(always)]
    fn clock_ticks() -> u64 {
        let mut mtimeh;
        let mut mtime;
        loop {
            mtimeh = Self::instance().clint.mtimeh.read().bits();
            mtime = Self::instance().clint.mtime.read().bits();

            // Re-read high-word to detect overflow in mtime
            if mtimeh == Self::instance().clint.mtimeh.read().bits() {
                // No overflow, time read successfully
                break;
            }

            // There was an overflow of mtime after mtimeh was read the first time.
            // Therefore mtime and mtimeh must be re-read.
        }

        mtime as u64 + ((mtimeh as u64) << 32)
    }

    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        let at = at.unwrap_or(u64::MAX);
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        // First set high-word to maximum value to prevent triggering the timer
        // with old high-word and new low-word.
        Self::instance()
            .clint
            .mtimecmph
            .write(|w| unsafe { w.bits(u32::MAX) });
        // Set new low-word
        Self::instance()
            .clint
            .mtimecmp
            .write(|w| unsafe { w.bits(at as u32) });
        // Set new high-word
        Self::instance()
            .clint
            .mtimecmph
            .write(|w| unsafe { w.bits((at >> 32) as u32) });
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }
}

impl CoreController for E310x {
    type Context = <RISCV32 as CoreController>::Context;
    type HardwareError = <RISCV32 as CoreController>::HardwareError;
    type StackAlignment = <RISCV32 as CoreController>::StackAlignment;

    const NUM_CORES: usize = 1;

    #[inline(always)]
    fn current_core_id() -> u8 {
        0
    }

    #[inline(always)]
    fn pend_service_call_on(_core: u8) {
        <Self as CoreController>::pend_service_call()
    }

    fn start_first_thread(idle_context: *mut Self::Context) -> ! {
        RISCV32::start_first_thread(idle_context)
    }

    fn on_abort() -> ! {
        RISCV32::on_abort()
    }

    fn on_exit(exit_code: i32) -> ! {
        RISCV32::on_exit(exit_code)
    }

    fn on_fault(info: &::scars_khal::FaultInfo) -> ! {
        RISCV32::on_fault(info)
    }

    fn on_breakpoint() {
        RISCV32::on_breakpoint();
    }

    fn on_idle() {
        RISCV32::on_idle();
    }

    fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        RISCV32::syscall(id, arg0, arg1, arg2)
    }

    fn current_thread_context() -> *const Self::Context {
        RISCV32::current_thread_context()
    }

    fn set_current_thread_context(context: *const Self::Context) {
        RISCV32::set_current_thread_context(context)
    }

    fn pend_service_call() {
        RISCV32::pend_service_call()
    }

    fn clear_service_call() {
        RISCV32::clear_service_call()
    }
}

unsafe impl Sync for E310x {}

/// Trap entry from `trap.S`. This core reports the architectural
/// interrupt causes, so the standard dispatch applies.
#[unsafe(no_mangle)]
extern "C" fn kernel_trap_handler(mepc: usize, mtval: usize, mcause: usize) {
    let (is_interrupt, code) = scars_arch_riscv::split_cause(mcause);
    // SAFETY: entered from the trap handler with interrupts disabled.
    unsafe {
        if is_interrupt {
            scars_arch_riscv::dispatch_standard_interrupt(code)
        } else {
            scars_arch_riscv::dispatch_exception(mepc, mtval, code)
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    unsafe {
        riscv::register::mie::set_msoft();
        start_kernel();
    }
}

pub type HAL = E310x;
