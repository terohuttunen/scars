#![no_std]
#![feature(sync_unsafe_cell)]
#![feature(linkage)]
use const_env::from_env;
use core::arch::global_asm;
use core::cell::SyncUnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32};
pub use defmt::println as printk;
pub use defmt::println as printkln;
use defmt_rtt as _;
use riscv::register::mstatus;
use scars_arch_riscv::RISCV32;
use scars_khal::*;

global_asm!(include_str!("start.S"));

// Re-export the PAC at crate root
pub use esp32c6 as pac;

// Static HAL instance
static HAL: SyncUnsafeCell<MaybeUninit<Esp32C6>> = SyncUnsafeCell::new(MaybeUninit::uninit());

/// Zero-sized: the PAC's peripheral handles are not `Sync`, so the
/// register blocks are reached through their constant addresses rather
/// than stored here.
pub struct Esp32C6 {
    _private: (),
}

impl Esp32C6 {
    /// CPU-interrupt controller: per-line enable, priority, threshold
    /// and claim. `PLIC_MX` and `INTPRI` are two register views of the
    /// same block; this uses the `mxint_*` view.
    #[inline(always)]
    fn plic() -> &'static esp32c6::plic_mx::RegisterBlock {
        unsafe { &*esp32c6::PLIC_MX::PTR }
    }

    /// Interrupt matrix: maps a peripheral source onto one of the 32
    /// CPU interrupt lines the controller above arbitrates.
    #[inline(always)]
    fn intmtx() -> &'static esp32c6::interrupt_core0::RegisterBlock {
        unsafe { &*esp32c6::INTERRUPT_CORE0::PTR }
    }

    /// Monotonic clock and alarm. The CLINT timer is unused: its
    /// frequency is undocumented and follows the CPU clock domain, it
    /// has no latch for a tear-free 64-bit read on RV32, and CLINT
    /// sources are exempt from threshold masking, so an alarm there
    /// would fire through a raised ceiling.
    #[inline(always)]
    fn systimer() -> &'static esp32c6::systimer::RegisterBlock {
        unsafe { &*esp32c6::SYSTIMER::PTR }
    }
}

impl HardwareAbstractionLayer for Esp32C6 {
    const NAME: &'static str = "esp32c6 (RISCV32)";

    fn instance() -> &'static Self {
        unsafe { (&*HAL.get()).assume_init_ref() }
    }

    unsafe fn init(hal: *mut Self) {
        unsafe {
            *hal = Esp32C6 { _private: () };

            // Drop every mapping the ROM left behind before interrupts
            // go live. The ROM services its USB-Serial-JTAG console from
            // an interrupt; leaving that mapped routes it into the
            // kernel's handler, which claims it and never services the
            // peripheral, taking the debug connection down.
            let plic = Self::plic();
            plic.mxint_enable()
                .write(|w| unsafe { w.cpu_mxint_enable().bits(0) });
            let intmtx = Self::intmtx();
            for source in 0..INTR_SOURCE_COUNT {
                intmtx
                    .core_0_intr_map(source)
                    .write(|w| unsafe { w.bits(0) });
            }

            // Everything the kernel needs arrives as an external
            // interrupt: peripherals and the SYSTIMER alarm through the
            // matrix, and only the service call as a CLINT source.
            riscv::register::mie::set_mext();
            riscv::register::mie::set_msoft();

            let systimer = Self::systimer();
            // Run counter unit 0 free-running, and route comparator 0
            // at it in target (one-shot) mode for alarms.
            systimer.conf().modify(|_, w| {
                w.clk_en().set_bit();
                w.timer_unit0_work_en().set_bit();
                w.target0_work_en().set_bit()
            });
            systimer
                .target_conf(ALARM_COMPARATOR)
                .modify(|_, w| w.timer_unit_sel().clear_bit().period_mode().clear_bit());
            // Route the comparator's interrupt onto our CPU line, then
            // give that line a priority and enable it: the matrix
            // mapping alone leaves it masked at the controller.
            Self::map_source(SYSTIMER_TARGET0_SOURCE, ALARM_CPU_INT);
            Self::set_interrupt_priority(ALARM_CPU_INT, Self::MAX_INTERRUPT_PRIORITY as u8);
            Self::enable_interrupt(ALARM_CPU_INT);
        }
    }
}

/// Descriptor the ROM bootloader reads to decide whether the app
/// partition is bootable. It has to be the first thing in the image's
/// first flash-mapped segment; the linker script places `.rodata_desc`
/// at the start of `.rodata` for that reason.
#[repr(C)]
pub struct AppDescriptor {
    magic_word: u32,
    secure_version: u32,
    reserv1: [u32; 2],
    version: [u8; 32],
    project_name: [u8; 32],
    time: [u8; 16],
    date: [u8; 16],
    idf_ver: [u8; 32],
    app_elf_sha256: [u8; 32],
    min_efuse_blk_rev_full: u16,
    max_efuse_blk_rev_full: u16,
    mmu_page_size: u8,
    reserv3: [u8; 3],
    reserv2: [u32; 18],
}

unsafe impl Sync for AppDescriptor {}

/// Pad `s` into a fixed-size, NUL-terminated field.
const fn field<const N: usize>(s: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && i < N - 1 {
        out[i] = b[i];
        i += 1;
    }
    out
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".flash.appdesc")]
#[used]
#[allow(non_upper_case_globals)]
pub static esp_app_desc: AppDescriptor = AppDescriptor {
    magic_word: 0xABCD_5432,
    secure_version: 0,
    reserv1: [0; 2],
    version: field("0.1.0"),
    project_name: field("scars"),
    time: field(""),
    date: field(""),
    idf_ver: field(""),
    app_elf_sha256: [0; 32],
    min_efuse_blk_rev_full: 0,
    max_efuse_blk_rev_full: u16::MAX,
    mmu_page_size: 0,
    reserv3: [0; 3],
    reserv2: [0; 18],
};

const _: () = assert!(core::mem::size_of::<AppDescriptor>() == 256);

/// Number of peripheral interrupt sources the matrix can map.
const INTR_SOURCE_COUNT: usize = 77;

/// SYSTIMER counter unit driving the monotonic clock.
const CLOCK_UNIT: usize = 0;
/// SYSTIMER comparator used for alarms.
const ALARM_COMPARATOR: usize = 0;
/// CPU interrupt line the SYSTIMER alarm is mapped onto. Reserved by
/// the khal; application interrupts must use a different line.
pub const ALARM_CPU_INT: u16 = 1;

/// Peripheral interrupt source number of `SYSTIMER_TARGET0_INTR`, i.e.
/// its index into the matrix's map registers (TRM table 10-1).
#[from_env]
const SYSTIMER_TARGET0_SOURCE: u16 = 57;

/// How far ahead of the counter an alarm target must be armed. The
/// programming sequence itself takes time, and a target the counter has
/// already reached never triggers.
const MIN_ALARM_LEAD_TICKS: u64 = 320;

/// The SYSTIMER counter and alarm are 52-bit: `LO` holds 32 bits and
/// `HI` only 20. At 16 MHz that wraps in about nine years.
const SYSTIMER_MAX_TICKS: u64 = (1 << 52) - 1;

/// Average SYSTIMER tick rate: XTAL scaled by a fractional divider to
/// f_XTAL / 2.5, i.e. 16 MHz, one tick per 1/16 us.
#[from_env]
const SYSTIMER_FREQ_HZ: u64 = 16_000_000;
pub const TIMER_FREQ_HZ: u64 = SYSTIMER_FREQ_HZ;

impl Esp32C6 {
    /// Point peripheral interrupt `source` at CPU interrupt line `line`.
    pub fn map_source(source: u16, line: u16) {
        Self::intmtx()
            .core_0_intr_map(source as usize)
            .write(|w| unsafe { w.bits(line as u32) });
    }
}

impl CoreController for Esp32C6 {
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
        <Self as CoreController>::on_exit(134)
    }

    /// Reports the exit through semihosting while a debugger is attached
    /// (`debugger_attached`), which services it. Without one, the
    /// semihosting `ebreak` is a breakpoint exception, and the fault
    /// path it enters exits again; the core parks instead, with
    /// interrupts disabled, where the next debugger connection finds it.
    /// Only the first caller reports: an `ebreak` the debugger leaves
    /// unserviced lands in the fault path, which exits through here and
    /// parks.
    fn on_exit(exit_code: i32) -> ! {
        use core::sync::atomic::{AtomicBool, Ordering};
        static EXITING: AtomicBool = AtomicBool::new(false);
        if !EXITING.swap(true, Ordering::Relaxed) && debugger_attached() {
            RISCV32::on_exit(exit_code)
        }
        unsafe { riscv::interrupt::disable() };
        loop {
            core::hint::spin_loop();
        }
    }

    fn on_fault(info: &::scars_khal::FaultInfo) -> ! {
        scars_arch_riscv::report_fault(info);
        <Self as CoreController>::on_exit(1)
    }

    /// An `ebreak` for the debugger; none without one attached.
    fn on_breakpoint() {
        if debugger_attached() {
            RISCV32::on_breakpoint();
        }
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

    /// The CLINT raises `mip.MSIE` a cycle or so after `msip` is
    /// written. The kernel expects the service call to be taken by the
    /// time this returns -- a caller that pends a block and then falls
    /// through would re-arm itself before the trap lands -- so wait for
    /// the pending bit to appear. The bound is for the case where the
    /// trap is taken inside the loop: the bit is already cleared again
    /// by the time the handler returns here.
    fn pend_service_call() {
        RISCV32::pend_service_call();
        for _ in 0..16 {
            let mip: usize;
            unsafe { core::arch::asm!("csrr {}, mip", out(reg) mip) };
            if (mip >> 3) & 1 == 1 {
                break;
            }
        }
    }

    fn clear_service_call() {
        RISCV32::clear_service_call()
    }
}

pub struct InterruptClaim {
    interrupt_number: u16,
    restore_threshold: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number
    }
}

impl InterruptController for Esp32C6 {
    /// `mxint_pri` is 4 bits: levels 0 (lowest) to 15.
    const MAX_INTERRUPT_PRIORITY: usize = 15;
    /// The controller arbitrates 32 CPU interrupt lines, so a scars
    /// interrupt number *is* a CPU line. Peripheral sources reach a
    /// line through [`Esp32C6::map_source`].
    const MAX_INTERRUPT_NUMBER: usize = 31;
    type InterruptClaim = InterruptClaim;

    #[inline(always)]
    fn get_interrupt_priority(interrupt_number: u16) -> u8 {
        Self::plic()
            .mxint_pri(interrupt_number as usize)
            .read()
            .cpu_mxint_pri()
            .bits()
    }

    #[inline(always)]
    fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let previous = Self::get_interrupt_priority(interrupt_number);
        Self::plic()
            .mxint_pri(interrupt_number as usize)
            .write(|w| unsafe { w.cpu_mxint_pri().bits(prio) });
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
        previous
    }

    /// scars reserves `MAX_INTERRUPT_PRIORITY` as the "no masking"
    /// sentinel, which the controller spells as threshold 0.
    #[inline(always)]
    fn get_interrupt_threshold() -> u8 {
        let raw = Self::plic().mxint_thresh().read().cpu_mxint_thresh().bits();
        if raw == 0 {
            Self::MAX_INTERRUPT_PRIORITY as u8
        } else {
            raw - 1
        }
    }

    /// The service call is a CLINT source, which the threshold does not
    /// cover ("Local CLINT interrupts cannot be masked using the
    /// threshold values", TRM 1.6), and it is left unmasked. It is the
    /// kernel's own reschedule signal: gating `mie.MSIE` alongside the
    /// threshold drops one pended while a ceiling is held, leaving
    /// `msip` set but never taken. Preemption is held off by the
    /// preempt lock instead.
    #[inline(always)]
    fn set_interrupt_threshold(threshold: u8) {
        // The controller delivers a line only while its priority is at
        // or above the threshold, so a scars ceiling of `N` -- which
        // masks priorities up to and including `N` -- is threshold
        // `N + 1`. Raw 0 is the "no masking" state; mapping a ceiling of
        // 0 onto it as well would make the two indistinguishable on
        // read-back, and a saved threshold would never be restored.
        let raised = (threshold as usize) < Self::MAX_INTERRUPT_PRIORITY;
        let thresh = if raised { threshold + 1 } else { 0 };
        Self::plic()
            .mxint_thresh()
            .write(|w| unsafe { w.cpu_mxint_thresh().bits(thresh) });
    }

    fn claim_interrupt() -> Self::InterruptClaim {
        let interrupt_number = Self::plic().mxint_claim().read().cpu_mxint_claim().bits() as u16;
        let restore_threshold = Self::get_interrupt_threshold();
        let interrupt_prio = Self::get_interrupt_priority(interrupt_number);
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
        // Edge-triggered lines latch until cleared.
        Self::plic().mxint_clear().write(|w| unsafe {
            w.cpu_mxint_clear()
                .bits(1 << (claim.interrupt_number as u32 & 31))
        });
    }

    fn enable_interrupt(interrupt_number: u16) {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let plic = Self::plic();
        let bits = plic.mxint_enable().read().cpu_mxint_enable().bits();
        plic.mxint_enable().write(|w| unsafe {
            w.cpu_mxint_enable()
                .bits(bits | 1 << (interrupt_number & 31))
        });
        // A CPU line raises the trap under its own `mcause`, so it is
        // gated by the `mie` bit of the same number rather than by the
        // architectural external-interrupt bit.
        unsafe {
            core::arch::asm!("csrs mie, {}", in(reg) 1u32 << (interrupt_number & 31));
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }

    fn disable_interrupt(interrupt_number: u16) {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let plic = Self::plic();
        let bits = plic.mxint_enable().read().cpu_mxint_enable().bits();
        plic.mxint_enable().write(|w| unsafe {
            w.cpu_mxint_enable()
                .bits(bits & !(1 << (interrupt_number & 31)))
        });
        unsafe {
            core::arch::asm!("csrc mie, {}", in(reg) 1u32 << (interrupt_number & 31));
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }

    #[inline(always)]
    fn interrupt_status() -> bool {
        mstatus::read().mie()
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

scars_khal::critical_section_impl!(Esp32C6);
scars_khal::idle_thread_hooks!(Esp32C6; 0);

impl AlarmClockController for Esp32C6 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;

    /// Latched read: trigger an update, wait for the capture, then read
    /// the halves. `LO` is re-read to catch a capture landing between
    /// the two loads (TRM 13.5.1).
    #[inline(always)]
    fn clock_ticks() -> u64 {
        let systimer = Self::systimer();
        loop {
            systimer.unit_op(CLOCK_UNIT).write(|w| w.update().set_bit());
            while !systimer
                .unit_op(CLOCK_UNIT)
                .read()
                .value_valid()
                .bit_is_set()
            {}

            let lo = systimer.unit_value(CLOCK_UNIT).lo().read().bits();
            let hi = systimer.unit_value(CLOCK_UNIT).hi().read().bits();
            if lo == systimer.unit_value(CLOCK_UNIT).lo().read().bits() {
                return ((hi as u64) << 32) | lo as u64;
            }
        }
    }

    /// The comparator triggers when the counter *reaches* the target, so
    /// unlike a `mtime`/`mtimecmp` pair it does not fire on a deadline
    /// that has already passed. The kernel does arm past deadlines --
    /// one that expires while the wakeup is being serviced, for
    /// instance -- so a target that is not comfortably ahead of the
    /// counter is pushed forward and re-armed until it is.
    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // Saturate rather than truncate: `u64::MAX` would keep only
        // the low 52 bits and fire almost immediately.
        let requested = at.unwrap_or(u64::MAX).min(SYSTIMER_MAX_TICKS);
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let systimer = Self::systimer();
        loop {
            let target = requested
                .max(Self::clock_ticks() + MIN_ALARM_LEAD_TICKS)
                .min(SYSTIMER_MAX_TICKS);
            // Drop any trigger still latched from the previous target:
            // the comparator does not re-raise while its status bit is
            // still set, so a stale one silences every later alarm.
            systimer.int_clr().write(|w| w.target0().clear_bit_by_one());
            // The comparator latches its target only while it is
            // stopped: writing `TRGT` and `COMP_LOAD` with it still
            // running leaves it comparing against the previous value.
            systimer
                .conf()
                .modify(|_, w| w.target0_work_en().clear_bit());
            systimer
                .trgt(ALARM_COMPARATOR)
                .lo()
                .write(|w| unsafe { w.bits(target as u32) });
            systimer
                .trgt(ALARM_COMPARATOR)
                .hi()
                .write(|w| unsafe { w.bits((target >> 32) as u32) });
            systimer
                .comp_load(ALARM_COMPARATOR)
                .write(|w| w.load().set_bit());
            systimer.conf().modify(|_, w| w.target0_work_en().set_bit());
            systimer.int_ena().modify(|_, w| w.target0().set_bit());
            // Re-check: if the counter reached the target while it was
            // being programmed, the trigger was missed.
            if Self::clock_ticks() < target {
                break;
            }
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }
}

unsafe impl Sync for Esp32C6 {}

/// Write key that unlocks the configuration registers of every watchdog
/// on this chip: the RTC watchdog, the super watchdog and both timer
/// group watchdogs.
const WDT_WKEY: u32 = 0x50D8_3AA1;

/// Turn off every watchdog the ROM bootloader leaves running. Without
/// this the chip resets out from under the kernel a few hundred
/// milliseconds after start.
fn disable_watchdogs() {
    let lp_wdt = unsafe { &*esp32c6::LP_WDT::PTR };
    lp_wdt
        .wdtwprotect()
        .write(|w| unsafe { w.wdt_wkey().bits(WDT_WKEY) });
    lp_wdt
        .wdtconfig0()
        .modify(|_, w| w.wdt_en().clear_bit().wdt_flashboot_mod_en().clear_bit());
    lp_wdt
        .wdtwprotect()
        .write(|w| unsafe { w.wdt_wkey().bits(0) });

    // Super watchdog: fed automatically from here on. It resets the
    // whole chip, USB-Serial-JTAG included, when it starves.
    lp_wdt
        .swd_wprotect()
        .write(|w| unsafe { w.swd_wkey().bits(WDT_WKEY) });
    lp_wdt
        .swd_conf()
        .modify(|_, w| w.swd_auto_feed_en().set_bit());
    lp_wdt
        .swd_wprotect()
        .write(|w| unsafe { w.swd_wkey().bits(0) });

    for timg in [esp32c6::TIMG0::PTR, esp32c6::TIMG1::PTR] {
        let timg = unsafe { &*timg };
        timg.wdtwprotect()
            .write(|w| unsafe { w.wdt_wkey().bits(WDT_WKEY) });
        timg.wdtconfig0()
            .modify(|_, w| w.wdt_en().clear_bit().wdt_flashboot_mod_en().clear_bit());
        // The configuration takes effect only once latched.
        timg.wdtconfig0()
            .modify(|_, w| w.wdt_conf_update_en().set_bit());
        timg.wdtwprotect()
            .write(|w| unsafe { w.wdt_wkey().bits(0) });
    }
}

/// Whether a debugger holds the core's debug module active, which an
/// `ebreak` then enters instead of raising a breakpoint exception. Read
/// from `ASSIST_DEBUG_CORE_0_DEBUG_MODE.DEBUG_MODULE_ACTIVE`, as ESP-IDF's
/// `esp_cpu_dbgr_is_attached` does.
fn debugger_attached() -> bool {
    // SAFETY: a read-only status register.
    unsafe { &*esp32c6::ASSIST_DEBUG::PTR }
        .cpu(0)
        .debug_mode()
        .read()
        .debug_module_active()
        .bit_is_set()
}

/// `mcause` of the CLINT software interrupt the service call is raised
/// through. It falls in the same numbering as the CPU interrupt lines,
/// so line 3 is reserved and must not be handed to a peripheral.
const SERVICE_CALL_CAUSE: u16 = 3;

const _: () = assert!(
    ALARM_CPU_INT != SERVICE_CALL_CAUSE,
    "the alarm cannot share a cause with the service call"
);

/// Trap entry from the vector table. This interrupt controller numbers
/// its 32 CPU lines into the `mcause` space, so an interrupt cause *is*
/// a CPU line rather than one of the architectural software/timer/
/// external values.
#[unsafe(no_mangle)]
extern "C" fn kernel_trap_handler(mepc: usize, mtval: usize, mcause: usize) {
    use scars_khal::callbacks::KernelCallbacks;

    let (is_interrupt, code) = scars_arch_riscv::split_cause(mcause);
    // SAFETY: entered from the trap handler with interrupts disabled.
    unsafe {
        if !is_interrupt {
            return scars_arch_riscv::dispatch_exception(mepc, mtval, code);
        }
        match code as u16 {
            SERVICE_CALL_CAUSE => {
                <Esp32C6 as CoreController>::clear_service_call();
                Esp32C6::kernel_service_call_handler()
            }
            ALARM_CPU_INT => {
                // The comparator holds the line asserted until it is
                // acknowledged at the source, and the controller latches
                // the line pending until it is cleared there too. This
                // path does not go through claim/complete, so both have
                // to be done here.
                Esp32C6::systimer()
                    .int_clr()
                    .write(|w| w.target0().clear_bit_by_one());
                Esp32C6::plic()
                    .mxint_clear()
                    .write(|w| unsafe { w.cpu_mxint_clear().bits(1 << ALARM_CPU_INT) });
                Esp32C6::kernel_wakeup_handler()
            }
            _ => Esp32C6::kernel_interrupt_handler(),
        }
    }
}

/// Entry point that `start.S` tail-calls once the stack, gp and .bss
/// are set up.
#[unsafe(no_mangle)]
pub extern "C" fn init() {
    disable_watchdogs();
    unsafe {
        start_kernel();
    }
}

pub type HAL = Esp32C6;
