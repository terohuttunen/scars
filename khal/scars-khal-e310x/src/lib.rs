#![no_std]
#![feature(linkage)]
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use defmt_semihosting as _;
use riscv::register::mstatus;
use scars_arch_riscv::RISCV32;
use scars_khal::*;
#[cfg(feature = "semihosting")]
pub use semihosting::println;

global_asm!(include_str!("start.S"));

// Re-export the PAC at crate root
pub use e310x as pac;

/// The khal's instance: written by `E310x::init`, read through
/// `E310x::instance`.
struct Instance(UnsafeCell<MaybeUninit<E310x>>);

// SAFETY: `write` runs once, before any `get`; every later access is
// through the shared reference `get` returns.
unsafe impl Sync for Instance where E310x: Sync {}

impl Instance {
    const fn new() -> Instance {
        Instance(UnsafeCell::new(MaybeUninit::uninit()))
    }

    /// Write the instance.
    ///
    /// # Safety
    /// Called once, before any `get`.
    unsafe fn write(&self, hal: E310x) {
        // SAFETY: the caller's contract: no reference to the instance
        // exists.
        unsafe { (*self.0.get()).write(hal) };
    }

    /// The instance.
    ///
    /// # Safety
    /// Called after `write`.
    unsafe fn get(&self) -> &E310x {
        // SAFETY: the caller's contract: `write` initialized the instance,
        // and nothing writes it again.
        unsafe { (*self.0.get()).assume_init_ref() }
    }
}

static HAL: Instance = Instance::new();

pub struct E310x {
    clint: e310x::CLINT,
    plic: e310x::PLIC,
}

impl HardwareAbstractionLayer for E310x {
    const NAME: &'static str = "e310x (RISCV32)";
}

impl E310x {
    /// The khal's instance. Any context once `init` has written it.
    fn instance() -> &'static Self {
        // SAFETY: `init` writes the instance ahead of `start_kernel`, and
        // so before any context that calls this runs.
        unsafe { HAL.get() }
    }

    /// Bring up the hardware the kernel takes and write the khal's
    /// instance.
    ///
    /// # Safety
    /// Called once, by the entry point of the default core, before any
    /// call of `instance` and ahead of `start_kernel`.
    unsafe fn init() {
        unsafe {
            let e310x::Peripherals { PLIC, CLINT, .. } = e310x::Peripherals::steal();
            // SAFETY: the caller's contract: `init` runs once, before any
            // call of `instance`.
            HAL.write(E310x {
                clint: CLINT,
                plic: PLIC,
            });

            // The first thread starts at the unmasked threshold, which
            // admits the service call and the kernel alarm.
            // SAFETY: no context has run yet, so none holds a ceiling.
            Self::set_interrupt_threshold(None);

            // Enable external interrupts in PLIC
            riscv::register::mie::set_mext();
        }
    }
}

/// The rate `mtime` counts at, `TICK_FREQ_HZ`. `SCARS_TIMER_FREQ_HZ` in the
/// build environment, a board manifest's `[env]` or an application's
/// `.cargo/config.toml`, replaces the default 10 MHz.
pub const TIMER_FREQ_HZ: u64 = match option_env!("SCARS_TIMER_FREQ_HZ") {
    Some(hz) => clock::parse_timer_freq_hz(hz),
    None => 10_000_000,
};

pub struct InterruptClaim {
    interrupt_number: u16,
    restore_threshold: Option<u8>,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number
    }
}

impl InterruptController for E310x {
    const MAX_INTERRUPT_PRIORITY: usize = 6;
    const MAX_INTERRUPT_NUMBER: usize = 52;
    const KERNEL_INTERRUPTS: &'static [u16] = &[];
    type InterruptClaim = InterruptClaim;

    /// A scars priority `p` is PLIC priority `p + 1`: PLIC priority 0
    /// never interrupts, and scars priority 0 is the service call's and
    /// the kernel alarm's, which a threshold of 0 masks. A source reads
    /// back 0 while the PLIC holds 0 for it, unconfigured.
    #[inline(always)]
    fn get_interrupt_priority(interrupt_number: u16) -> u8 {
        let plic = Self::instance().plic.priority[interrupt_number as usize]
            .read()
            .bits() as u8;
        plic.saturating_sub(1)
    }

    /// Panics above `MAX_INTERRUPT_PRIORITY`, which is PLIC priority 7.
    #[inline(always)]
    unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        assert!(
            (prio as usize) <= Self::MAX_INTERRUPT_PRIORITY,
            "E310x interrupt priorities are 0 to MAX_INTERRUPT_PRIORITY",
        );
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let previous_priority = Self::get_interrupt_priority(interrupt_number);
        Self::instance().plic.priority[interrupt_number as usize]
            .write(|w| unsafe { w.bits(prio as u32 + 1) });
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
        previous_priority
    }

    /// A scars threshold `Some(t)` is PLIC threshold `t + 1`, which
    /// masks the sources of scars priority `t` and below; `None` is PLIC
    /// threshold 0, which masks none.
    #[inline(always)]
    fn get_interrupt_threshold() -> Option<u8> {
        match Self::instance().plic.threshold.read().bits() as u8 {
            0 => None,
            plic => Some(plic - 1),
        }
    }

    /// The service call and the kernel alarm are not PLIC sources. They
    /// run at the lowest priority, which every `Some` masks: `Some`
    /// masks the machine timer interrupt, the alarm, in `mie`, and
    /// `None` unmasks it; the service call runs as the outermost trap
    /// returns to a thread whose threshold is `None`. A thread unmasking
    /// its threshold runs a requested one here.
    ///
    /// `trap.S` restores the PLIC threshold across a thread switch
    /// without the timer mask. Both sides of a switch are at `None`: the
    /// service call switches away only from a thread at `None`, and a
    /// thread resumes at the threshold it was switched away at.
    #[inline(always)]
    unsafe fn set_interrupt_threshold(threshold: Option<u8>) {
        let plic_threshold = match threshold {
            Some(threshold) => {
                // SAFETY: masks one interrupt source; touches no memory.
                unsafe { riscv::register::mie::clear_mtimer() };
                threshold + 1
            }
            None => {
                // SAFETY: unmasks the alarm, whose trap only requests
                // the kernel alarm.
                unsafe { riscv::register::mie::set_mtimer() };
                0
            }
        };
        Self::instance()
            .plic
            .threshold
            .write(|w| unsafe { w.bits(plic_threshold as u32) });
        scars_arch_riscv::deliver_service_call();
    }

    unsafe fn claim_interrupt() -> Self::InterruptClaim {
        let interrupt_number = Self::instance().plic.claim.read().bits() as u16;
        let restore_threshold = Self::get_interrupt_threshold();
        let interrupt_prio = Self::get_interrupt_priority(interrupt_number as u16);
        // SAFETY: the threshold rises to the claimed interrupt's priority;
        // its dispatch holds no ceiling yet.
        unsafe { Self::set_interrupt_threshold(Some(interrupt_prio)) };
        // The trap entry cleared `mstatus.MIE`; setting it lets a
        // higher-priority interrupt preempt the handler. The local lock
        // is not held: the interrupted context had interrupts enabled.
        unsafe { mstatus::set_mie() };
        InterruptClaim {
            interrupt_number,
            restore_threshold,
        }
    }

    unsafe fn complete_interrupt(claim: Self::InterruptClaim) {
        // `claim_interrupt` set `mstatus.MIE` for nesting; the trap exit
        // runs with it clear, and its `mret` restores the interrupted
        // context's state.
        unsafe { mstatus::clear_mie() };
        // SAFETY: the threshold in force before the dispatch, whose
        // sections have ended.
        unsafe { Self::set_interrupt_threshold(claim.restore_threshold) };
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

    /// The last release in a thread runs a service call requested
    /// under the lock.
    #[inline(always)]
    unsafe fn release_local_lock() {
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe { scars_arch_riscv::release_local_lock(&LOCAL_LOCK_DEPTH, &LOCAL_LOCK_SAVED) };
        scars_arch_riscv::deliver_service_call();
    }

    #[inline(always)]
    fn local_lock_depth() -> u32 {
        // Relaxed: written by this core alone.
        LOCAL_LOCK_DEPTH.load(Ordering::Relaxed)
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
    /// Every threshold but `None` masks the machine timer interrupt,
    /// the alarm, in `mie`.
    const ALARM_PRIORITY: u8 = 0;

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
        // Interrupts masked against the machine timer trap's write of
        // `mtimecmph`, outside the local lock's count: the section
        // releases every local lock it takes, and requests no service
        // call for a release to deliver.
        let was_enabled = scars_arch_riscv::mask_interrupts();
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
        scars_arch_riscv::restore_interrupts(was_enabled);
    }
}

impl CoreController for E310x {
    type Context = <RISCV32 as CoreController>::Context;
    type HardwareError = <RISCV32 as CoreController>::HardwareError;
    type StackMemory<const SIZE: usize> = <RISCV32 as CoreController>::StackMemory<SIZE>;
    const MIN_STACK_SIZE: usize = <RISCV32 as CoreController>::MIN_STACK_SIZE;
    /// A guard in PMP entry 1.
    const STACK_GUARD_SIZE: Option<usize> = <RISCV32 as CoreController>::STACK_GUARD_SIZE;
    const SERVICE_CALL_PRIORITY: Option<u8> = <RISCV32 as CoreController>::SERVICE_CALL_PRIORITY;

    const NUM_CORES: usize = 1;

    #[inline(always)]
    fn current_core_id() -> u8 {
        0
    }

    #[inline(always)]
    fn pend_service_call_on(_core: u8) {
        <Self as CoreController>::pend_service_call()
    }

    unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
        // SAFETY: the caller's contract.
        unsafe { RISCV32::start_first_thread(idle_context) }
    }

    fn on_abort() -> ! {
        RISCV32::on_abort()
    }

    fn on_exit(exit_code: i32) -> ! {
        RISCV32::on_exit(exit_code)
    }

    fn on_fault(report: &::scars_khal::FaultReport<'_, Self>) -> ! {
        scars_arch_riscv::on_fault(report)
    }

    fn on_idle() {
        RISCV32::on_idle();
    }

    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        // SAFETY: the caller's contract.
        unsafe { RISCV32::syscall(id, arg0, arg1, arg2) }
    }

    fn current_thread_context() -> *const Self::Context {
        RISCV32::current_thread_context()
    }

    unsafe fn set_current_thread_context(context: *const Self::Context) {
        // SAFETY: the caller's contract.
        unsafe { RISCV32::set_current_thread_context(context) }
    }

    fn pend_service_call() {
        RISCV32::pend_service_call()
    }

    fn clear_service_call() {
        RISCV32::clear_service_call()
    }
}

unsafe impl Sync for E310x {}

/// `mcause` code of the machine timer interrupt, the kernel alarm.
const ALARM_CAUSE: usize = 7;

/// Trap entry from `trap.S`. This core reports the architectural
/// interrupt causes, so the standard dispatch applies to the external
/// ones. The machine timer interrupt stays asserted while `mtime` is at
/// or past `mtimecmp`, so its trap disarms the timer before requesting
/// the kernel alarm, which re-arms it. A trap returning to a thread
/// (`outermost` non-zero) runs the requested service call last.
#[unsafe(no_mangle)]
extern "C" fn kernel_trap_handler(mepc: usize, mtval: usize, mcause: usize, outermost: usize) {
    let (is_interrupt, code) = scars_arch_riscv::split_cause(mcause);
    // SAFETY: entered from the trap handler with interrupts disabled.
    unsafe {
        if is_interrupt && code == ALARM_CAUSE {
            E310x::set_wakeup(None);
            scars_arch_riscv::request_alarm();
        } else if is_interrupt {
            scars_arch_riscv::dispatch_standard_interrupt(code)
        } else {
            scars_arch_riscv::dispatch_exception(mepc, mtval, code)
        }
        scars_arch_riscv::run_service_call_at_trap_exit(outermost != 0);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    // SAFETY: the default core's entry point runs once, and `init`
    // brings up the hardware ahead of `start_kernel`.
    unsafe {
        E310x::init();
        E310x::start_kernel();
    }
}

pub type HAL = E310x;
