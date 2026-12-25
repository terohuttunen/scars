#![no_std]
#![feature(linkage)]
use const_env::env_item;
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
pub use defmt::println;
use defmt_rtt as _;
use riscv::register::mstatus;
use scars_arch_riscv::RISCV32;
use scars_khal::*;

global_asm!(include_str!("start.S"));

// Re-export the PAC at crate root
pub use esp32c6 as pac;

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
}

impl Esp32C6 {
    /// Bring up the hardware the kernel takes and write the khal's
    /// instance.
    ///
    /// # Safety
    /// Called once, by the entry point of the default core, ahead of
    /// `start_kernel`.
    unsafe fn init() {
        unsafe {
            // Drop every mapping the ROM left behind before interrupts
            // go live. The ROM services its USB-Serial-JTAG console from
            // an interrupt; leaving that mapped routes it into the
            // kernel's handler, which claims it and never services the
            // peripheral, taking the debug connection down.
            let plic = Self::plic();
            plic.mxint_enable().write(|w| w.cpu_mxint_enable().bits(0));
            let intmtx = Self::intmtx();
            for source in 0..INTR_SOURCE_COUNT {
                intmtx.core_0_intr_map(source).write(|w| w.bits(0));
            }

            // Everything the kernel takes as an interrupt arrives as an
            // external one: peripherals and the SYSTIMER alarm through
            // the matrix. The service call is not an interrupt.
            riscv::register::mie::set_mext();

            // The boot ROM leaves the threshold raised; the first thread
            // starts at the unmasked one, which admits the service call.
            // SAFETY: no context has run yet, so none holds a ceiling.
            Self::set_interrupt_threshold(None);

            let systimer = Self::systimer();
            // Run counter unit 0 free-running, and route comparator 0
            // at it in target (one-shot) mode for alarms. The comparator
            // stays stopped until `set_wakeup` loads its first target.
            systimer.conf().modify(|_, w| {
                w.clk_en().set_bit();
                w.timer_unit0_work_en().set_bit()
            });
            systimer
                .target_conf(ALARM_COMPARATOR)
                .modify(|_, w| w.timer_unit_sel().clear_bit().period_mode().clear_bit());
            systimer.int_ena().modify(|_, w| w.target0().set_bit());
            // Route the comparator's interrupt onto our CPU line, then
            // give that line a priority and enable it: the matrix
            // mapping alone leaves it masked at the controller. The
            // priority is the lowest, which every threshold but `None`
            // masks: the kernel alarm runs at the lowest priority, and
            // its trap preempts no handler.
            Self::map_source(SYSTIMER_TARGET0_SOURCE, ALARM_CPU_INT);
            // SAFETY: the alarm's CPU line, in `KERNEL_INTERRUPTS`, which no
            // handler is attached to.
            Self::set_interrupt_priority(
                ALARM_CPU_INT,
                <Self as AlarmClockController>::ALARM_PRIORITY,
            );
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

/// The CPU lines of the core-local interrupts, 0, 3, 4 and 7, which the
/// controller's threshold does not mask and the matrix does not route
/// to (TRM §1.6.2, §10.3.2).
const CORE_LOCAL_LINES: u32 = 1 << 0 | 1 << 3 | 1 << 4 | 1 << 7;

/// Peripheral interrupt source number of `SYSTIMER_TARGET0_INTR`, i.e.
/// its index into the matrix's map registers (TRM table 10-1).
#[env_item]
const SYSTIMER_TARGET0_SOURCE: u16 = 57;

/// The SYSTIMER counter and alarm are 52-bit: `LO` holds 32 bits and
/// `HI` only 20. At 16 MHz that wraps in about nine years.
const SYSTIMER_MAX_TICKS: u64 = (1 << 52) - 1;

/// The SYSTIMER's average tick rate, `TICK_FREQ_HZ`: XTAL scaled by a
/// fractional divider to f_XTAL / 2.5, i.e. 16 MHz, one tick per 1/16 us.
/// `SCARS_TIMER_FREQ_HZ` in the build environment, a board manifest's
/// `[env]` or an application's `.cargo/config.toml`, replaces it.
pub const TIMER_FREQ_HZ: u64 = match option_env!("SCARS_TIMER_FREQ_HZ") {
    Some(hz) => clock::parse_timer_freq_hz(hz),
    None => 16_000_000,
};

impl Esp32C6 {
    /// Point peripheral interrupt `source` at CPU interrupt line `line`;
    /// line 0 disconnects it (TRM §10.3.3.3). Panics for another
    /// core-local line.
    pub fn map_source(source: u16, line: u16) {
        if line != 0 {
            Self::check_line(line);
        }
        Self::intmtx()
            .core_0_intr_map(source as usize)
            .write(|w| unsafe { w.bits(line as u32) });
    }

    /// Panics unless `line` is a CPU line the matrix routes to and the
    /// threshold masks.
    #[inline(always)]
    fn check_line(line: u16) {
        assert!(
            line as usize <= <Self as InterruptController>::MAX_INTERRUPT_NUMBER
                && CORE_LOCAL_LINES & 1 << line == 0,
            "ESP32-C6 interrupt lines are 1, 2, 5, 6 and 8 to 31",
        );
    }

    /// Complete the controller writes made with `mstatus.MIE` clear
    /// before it can be set again, as TRM §1.6.3.1 prescribes for every
    /// change to the controller's registers.
    #[inline(always)]
    fn complete_controller_writes() {
        // SAFETY: orders this hart's memory and I/O accesses; changes
        // no state.
        unsafe { core::arch::asm!("fence", options(nostack, preserves_flags)) };
    }

    /// Write `threshold` to the controller and complete the write. With
    /// `mstatus.MIE` clear.
    #[inline(always)]
    fn write_threshold(threshold: Option<u8>) {
        // The controller delivers a line only while its priority is at
        // or above the threshold, so `Some(t)` -- which masks priorities
        // up to and including `t` -- is threshold `t + 1`, and `None`
        // is threshold 0.
        let thresh = match threshold {
            Some(threshold) => threshold + 1,
            None => 0,
        };
        Self::plic()
            .mxint_thresh()
            .write(|w| unsafe { w.cpu_mxint_thresh().bits(thresh) });
        Self::complete_controller_writes();
    }
}

impl CoreController for Esp32C6 {
    type Context = <RISCV32 as CoreController>::Context;
    type HardwareError = <RISCV32 as CoreController>::HardwareError;
    type StackMemory<const SIZE: usize> = <RISCV32 as CoreController>::StackMemory<SIZE>;
    const MIN_STACK_SIZE: usize = <RISCV32 as CoreController>::MIN_STACK_SIZE;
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
        riscv::interrupt::disable();
        loop {
            core::hint::spin_loop();
        }
    }

    fn on_fault(report: &::scars_khal::FaultReport<'_, Self>) -> ! {
        scars_arch_riscv::report_fault(report);
        <Self as CoreController>::on_exit(report.error.code().exit_code())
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

pub struct InterruptClaim {
    interrupt_number: u16,
    restore_threshold: Option<u8>,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number
    }
}

impl InterruptController for Esp32C6 {
    /// `mxint_pri` is 4 bits, levels 0 (lowest) to 15. A threshold of
    /// `Some(t)` is controller threshold `t + 1`, which stays within 4
    /// bits up to level 14.
    const MAX_INTERRUPT_PRIORITY: usize = 14;
    /// The controller arbitrates 32 CPU interrupt lines, so a scars
    /// interrupt number *is* a CPU line. Peripheral sources reach a
    /// line through [`Esp32C6::map_source`]. Lines 0, 3, 4 and 7 are the
    /// core-local interrupts, for which the controller calls panic.
    const MAX_INTERRUPT_NUMBER: usize = 31;
    /// The kernel alarm's line.
    const KERNEL_INTERRUPTS: &'static [u16] = &[ALARM_CPU_INT];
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
    unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        Self::check_line(interrupt_number);
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let previous = Self::get_interrupt_priority(interrupt_number);
        Self::plic()
            .mxint_pri(interrupt_number as usize)
            .write(|w| unsafe { w.cpu_mxint_pri().bits(prio) });
        Self::complete_controller_writes();
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
        previous
    }

    /// `None` is controller threshold 0, which masks no line.
    #[inline(always)]
    fn get_interrupt_threshold() -> Option<u8> {
        match Self::plic().mxint_thresh().read().cpu_mxint_thresh().bits() {
            0 => None,
            raw => Some(raw - 1),
        }
    }

    /// The service call and the kernel alarm run at the lowest priority:
    /// the service call as the outermost trap returns to a thread whose
    /// threshold is unmasked, the alarm on a line at priority 0. The
    /// release of the local lock the write is made under runs a
    /// requested service call that the new threshold admits.
    #[inline(always)]
    unsafe fn set_interrupt_threshold(threshold: Option<u8>) {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        Self::write_threshold(threshold);
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }

    /// Claims the line the trap was taken for, which `mcause` names while
    /// `mstatus.MIE` stays clear.
    unsafe fn claim_interrupt() -> Self::InterruptClaim {
        let interrupt_number = riscv::register::mcause::read().code() as u16;
        let restore_threshold = Self::get_interrupt_threshold();
        let interrupt_prio = Self::get_interrupt_priority(interrupt_number);
        // The trap entry cleared `mstatus.MIE`.
        Self::write_threshold(Some(interrupt_prio));
        // Setting `mstatus.MIE` lets a higher-priority interrupt preempt
        // the handler. The local lock is not held: the interrupted
        // context had interrupts enabled.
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
        Self::write_threshold(claim.restore_threshold);
    }

    fn enable_interrupt(interrupt_number: u16) {
        Self::check_line(interrupt_number);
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
        Self::complete_controller_writes();
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }

    fn disable_interrupt(interrupt_number: u16) {
        Self::check_line(interrupt_number);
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
        Self::complete_controller_writes();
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

scars_khal::critical_section_impl!(Esp32C6);
scars_khal::idle_thread_hooks!(Esp32C6; 0);

impl AlarmClockController for Esp32C6 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;
    /// The priority `init` gives `ALARM_CPU_INT`, the alarm's line.
    const ALARM_PRIORITY: u8 = 0;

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

    /// A target loaded into the stopped comparator raises the alarm when
    /// the counter reaches it once the comparator runs again, and at once
    /// when the counter has already passed it; one loaded into the
    /// running comparator raises it only when reached. The comparator is
    /// stopped around each load, so a deadline that has passed alarms
    /// immediately.
    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // Saturate rather than truncate: `u64::MAX` would keep only
        // the low 52 bits and fire almost immediately.
        let target = at.unwrap_or(u64::MAX).min(SYSTIMER_MAX_TICKS);
        // Interrupts masked against the alarm trap's clear of the
        // comparator's interrupt, outside the local lock's count: the
        // section releases every local lock it takes, and requests no
        // service call for a release to deliver.
        let was_enabled = scars_arch_riscv::mask_interrupts();
        let systimer = Self::systimer();
        systimer
            .conf()
            .modify(|_, w| w.target0_work_en().clear_bit());
        // The previous target's alarm stays raised until cleared, and
        // the comparator raises no other while it is.
        systimer.int_clr().write(|w| w.target0().clear_bit_by_one());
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
        scars_arch_riscv::restore_interrupts(was_enabled);
    }
}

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

/// Trap entry from the vector table. This interrupt controller numbers
/// its 32 CPU lines into the `mcause` space, so an interrupt cause *is*
/// a CPU line rather than one of the architectural software/timer/
/// external values. A trap returning to a thread (`outermost` non-zero)
/// runs the requested service call last.
#[unsafe(no_mangle)]
extern "C" fn kernel_trap_handler(mepc: usize, mtval: usize, mcause: usize, outermost: usize) {
    use scars_khal::callbacks::KernelCallbacks;

    let (is_interrupt, code) = scars_arch_riscv::split_cause(mcause);
    // SAFETY: entered from the trap handler with interrupts disabled.
    unsafe {
        if !is_interrupt {
            scars_arch_riscv::dispatch_exception(mepc, mtval, code);
        } else if code as u16 == ALARM_CPU_INT {
            // The comparator's alarm is level-type: it holds the line
            // asserted until acknowledged at the source (TRM §13.4.5),
            // which this path does before requesting the kernel alarm.
            Esp32C6::systimer()
                .int_clr()
                .write(|w| w.target0().clear_bit_by_one());
            scars_arch_riscv::request_alarm();
        } else {
            Esp32C6::kernel_interrupt_handler();
        }
        scars_arch_riscv::run_service_call_at_trap_exit(outermost != 0);
    }
}

/// Entry point that `start.S` tail-calls once the stack, gp and .bss
/// are set up.
#[unsafe(no_mangle)]
pub extern "C" fn init() {
    disable_watchdogs();
    // SAFETY: the default core's entry point runs once, and `init`
    // brings up the hardware ahead of `start_kernel`.
    unsafe {
        Esp32C6::init();
        Esp32C6::start_kernel();
    }
}

pub type HAL = Esp32C6;
