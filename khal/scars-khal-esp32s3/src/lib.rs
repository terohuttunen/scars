#![no_std]
#![feature(linkage)]
#![feature(asm_experimental_arch)]
use const_env::env_item;
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, Ordering};
pub use defmt::println;
use defmt_rtt as _;
use scars_arch_xtensa::{
    LOCAL_LOCK_DEPTH, LOCAL_LOCK_SAVED, MAX_CORES, SOFTWARE_LINE, Xtensa, XtensaTrapFrame, core_id,
};
use scars_khal::*;

global_asm!(include_str!("start.S"));

mod global_lock;
mod multicore;

// Re-export the PAC at crate root
pub use esp32s3 as pac;

/// Zero-sized: the PAC's peripheral handles are not `Sync`, and the
/// register blocks are reached through their constant addresses.
pub struct Esp32S3 {
    _private: (),
}

impl Esp32S3 {
    /// Monotonic clock and alarms: counter unit 0, which both cores read,
    /// and a comparator per core. The CCOMPARE timers of the cores count
    /// CPU cycles, whose rate follows the CPU clock.
    #[inline(always)]
    fn systimer() -> &'static esp32s3::systimer::RegisterBlock {
        unsafe { &*esp32s3::SYSTIMER::PTR }
    }
}

impl HardwareAbstractionLayer for Esp32S3 {
    const NAME: &'static str = "esp32s3 (Xtensa LX7)";
}

impl Esp32S3 {
    /// Bring up the hardware the kernel takes, and start core 1.
    ///
    /// # Safety
    /// Called once, by the entry point of the default core, ahead of
    /// `start_kernel`.
    unsafe fn init() {
        // Run counter unit 0 free-running, also while a core is stalled.
        Self::systimer().conf().modify(|_, w| {
            w.clk_en().set_bit();
            w.timer_unit0_core0_stall_en().clear_bit();
            w.timer_unit0_core1_stall_en().clear_bit();
            w.timer_unit0_work_en().set_bit()
        });
        // A doorbell an earlier run left rung would dispatch a service
        // call before the core's scheduler exists.
        multicore::clear(0);
        multicore::clear(1);
        // SAFETY: core 1 is held in reset, and touches none of the
        // registers this sets up.
        unsafe { Self::init_core_interrupts(0) };
        multicore::launch_core1();
    }

    /// Set up the interrupts of `core`, the calling core: disconnect
    /// every source, enable the kernel's lines, and route the core's
    /// alarm comparator and doorbell to its kernel line, which is level 1,
    /// the level of interrupt priority 0. Every threshold but `None`
    /// masks them, and their traps preempt no handler.
    ///
    /// # Safety
    /// Once per core, by its entry point, while the other core leaves the
    /// SYSTIMER's interrupt enables untouched.
    pub(crate) unsafe fn init_core_interrupts(core: usize) {
        // Drop every mapping the ROM and the bootloader left behind before
        // interrupts go live: the ROM services its USB-Serial-JTAG console
        // from an interrupt, which the kernel's dispatch would neither
        // claim nor service.
        for source in 0..INTR_SOURCE_COUNT {
            write_map(core, source as u16, DISABLED_LINE);
        }
        scars_arch_xtensa::clear_lines(u32::MAX);
        // SAFETY: the kernel dispatches each of these lines; no source is
        // routed to a priority's line yet.
        unsafe {
            scars_arch_xtensa::set_enabled_lines(
                1 << SOFTWARE_LINE
                    | 1 << KERNEL_LINE
                    | 1 << PRIORITY_LINES[0]
                    | 1 << PRIORITY_LINES[1]
                    | 1 << PRIORITY_LINES[2],
            )
        };

        let systimer = Self::systimer();
        // The core's comparator on counter unit 0, in target (one-shot)
        // mode. It stays stopped until `set_wakeup` loads its first
        // target.
        systimer
            .target_conf(core)
            .modify(|_, w| w.timer_unit_sel().clear_bit().period_mode().clear_bit());
        systimer
            .int_ena()
            .modify(|r, w| unsafe { w.bits(r.bits() | 1 << core) });
        write_map(core, ALARM_SOURCES[core], KERNEL_LINE);
        write_map(core, multicore::DOORBELL_SOURCES[core], KERNEL_LINE);
    }
}

/// Descriptor the bootloader reads to decide whether the app partition is
/// bootable. It has to be the first thing in the image's first
/// flash-mapped segment; the linker script places `.flash.appdesc` at the
/// start of `.rodata` for that reason.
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

/// Number of peripheral interrupt sources the matrix can map (TRM
/// §9.3.1). A scars interrupt number *is* a source.
const INTR_SOURCE_COUNT: usize = 99;

/// Words of the matrix's interrupt status, one bit per source.
const STATUS_WORDS: usize = INTR_SOURCE_COUNT.div_ceil(32);

/// Base of the interrupt matrix. Core `n`'s map registers sit at
/// `0x800 * n + 4 * source`, and its status words at
/// `0x800 * n + 0x18C + 4 * word` (TRM §9.4).
const INTMTX_BASE: usize = 0x600C_2000;

/// The CPU line the kernel's own sources are routed to: level 1,
/// level-triggered (TRM table 9.3-2).
const KERNEL_LINE: u32 = 0;

/// The CPU line each interrupt priority's sources are routed to: the
/// level-triggered lines of levels 1, 2 and 3 (TRM table 9.3-2).
const PRIORITY_LINES: [u32; 3] = [1, 19, 23];

/// An internal CPU line, which no peripheral source reaches: routing a
/// source there disconnects it (TRM §9.3.3.3).
const DISABLED_LINE: u32 = 16;

/// SYSTIMER counter unit driving the monotonic clock.
const CLOCK_UNIT: usize = 0;

/// Peripheral interrupt source numbers of `SYSTIMER_TARGET0_INT` and
/// `SYSTIMER_TARGET1_INT`, i.e. their indexes into the matrix's map
/// registers (TRM table 9.3-1).
#[env_item]
const SYSTIMER_TARGET0_SOURCE: u16 = 57;
#[env_item]
const SYSTIMER_TARGET1_SOURCE: u16 = 58;

/// The alarm source of each core: core `n`'s alarm is comparator `n`.
const ALARM_SOURCES: [u16; 2] = [SYSTIMER_TARGET0_SOURCE, SYSTIMER_TARGET1_SOURCE];

/// `SYSTIMER_TARGETn_WORK_EN` in `SYSTIMER_CONF`, for comparator `n`.
const fn target_work_en(comparator: usize) -> u32 {
    1 << (24 - comparator)
}

/// Held by `set_wakeup` across its writes to the SYSTIMER, whose `CONF`
/// register holds the comparators of both cores: a read-modify-write of
/// it by one core would undo the other's. Claimed with `Acquire` and
/// released with `Release`, which pair with each other.
static SYSTIMER_LOCK: AtomicBool = AtomicBool::new(false);

/// The SYSTIMER counter and alarm are 52-bit: `LO` holds 32 bits and
/// `HI` only 20. At 16 MHz that wraps in about nine years.
const SYSTIMER_MAX_TICKS: u64 = (1 << 52) - 1;

/// The SYSTIMER's average tick rate, `TICK_FREQ_HZ`: XTAL scaled by a
/// fractional divider to f_XTAL / 2.5, i.e. 16 MHz, one tick per 1/16 us
/// (TRM §11.4). `SCARS_TIMER_FREQ_HZ` in the build environment, a board
/// manifest's `[env]` or an application's `.cargo/config.toml`, replaces
/// it.
pub const TIMER_FREQ_HZ: u64 = match option_env!("SCARS_TIMER_FREQ_HZ") {
    Some(hz) => clock::parse_timer_freq_hz(hz),
    None => 16_000_000,
};

/// Route `source` to CPU line `line` of core `core`.
fn write_map(core: usize, source: u16, line: u32) {
    let address = INTMTX_BASE + 0x800 * core + 4 * source as usize;
    // SAFETY: the map register of an existing source, which takes a line
    // number.
    unsafe { core::ptr::write_volatile(address as *mut u32, line) };
}

/// Status word `word` of core `core`: the sources asserting their
/// interrupt.
fn read_status(core: usize, word: usize) -> u32 {
    let address = INTMTX_BASE + 0x800 * core + 0x18C + 4 * word;
    // SAFETY: a read-only status register.
    unsafe { core::ptr::read_volatile(address as *const u32) }
}

/// The priority of each source, which routes it to that priority's line
/// while it is enabled. Written by `set_interrupt_priority` under the
/// local lock; read under it and by the dispatch on any core. Relaxed:
/// a source's priority changes while no handler of it runs.
static PRIORITY: [AtomicU8; INTR_SOURCE_COUNT] = [const { AtomicU8::new(0) }; INTR_SOURCE_COUNT];

/// The sources each core routes to each priority's line, one bit per
/// source. Written by `enable_interrupt`, `disable_interrupt` and
/// `set_interrupt_priority` on their core, under its local lock; read by
/// that core's dispatch. Relaxed: the core's own state.
static ROUTED: [[[AtomicU32; STATUS_WORDS]; 3]; MAX_CORES] =
    [const { [const { [const { AtomicU32::new(0) }; STATUS_WORDS] }; 3] }; MAX_CORES];

/// The source each core's dispatch at each priority found asserted, for
/// `claim_interrupt`. Written by `dispatch_priority` before it enters the
/// kernel's handler, and read by the claim of that dispatch: dispatches
/// at one priority on one core do not nest. Relaxed: the core's own
/// state.
static DISPATCHED: [[AtomicU16; 3]; MAX_CORES] =
    [const { [const { AtomicU16::new(0) }; 3] }; MAX_CORES];

impl Esp32S3 {
    /// Panics unless `source` is a peripheral interrupt source.
    #[inline(always)]
    fn check_source(source: u16) {
        assert!(
            (source as usize) < INTR_SOURCE_COUNT,
            "ESP32-S3 interrupt sources are 0 to 98"
        );
    }

    /// The lowest source routed to `priority`'s line of `core` that is
    /// asserting its interrupt.
    fn asserted_source(core: usize, priority: usize) -> Option<u16> {
        for word in 0..STATUS_WORDS {
            let asserted =
                read_status(core, word) & ROUTED[core][priority][word].load(Ordering::Relaxed);
            if asserted != 0 {
                return Some((32 * word as u32 + asserted.trailing_zeros()) as u16);
            }
        }
        None
    }

    /// Mark `source` routed to `priority`'s line of `core`, or not.
    fn set_routed(core: usize, priority: usize, source: u16, routed: bool) {
        let word = &ROUTED[core][priority][source as usize / 32];
        let bit = 1 << (source % 32);
        let words = word.load(Ordering::Relaxed);
        word.store(
            if routed { words | bit } else { words & !bit },
            Ordering::Relaxed,
        );
    }

    fn is_routed(core: usize, priority: usize, source: u16) -> bool {
        ROUTED[core][priority][source as usize / 32].load(Ordering::Relaxed) & 1 << (source % 32)
            != 0
    }
}

impl CoreController for Esp32S3 {
    type Context = <Xtensa as CoreController>::Context;
    type HardwareError = <Xtensa as CoreController>::HardwareError;
    type StackMemory<const SIZE: usize> = <Xtensa as CoreController>::StackMemory<SIZE>;
    const MIN_STACK_SIZE: usize = <Xtensa as CoreController>::MIN_STACK_SIZE;
    const SERVICE_CALL_PRIORITY: Option<u8> = <Xtensa as CoreController>::SERVICE_CALL_PRIORITY;

    /// The PRO CPU, core 0, and the APP CPU, core 1, each under its own
    /// scheduler.
    const NUM_CORES: usize = 2;

    #[inline(always)]
    fn current_core_id() -> u8 {
        core_id() as u8
    }

    /// Rings the doorbell of a core other than the calling one.
    #[inline(always)]
    fn pend_service_call_on(core: u8) {
        if core as usize == core_id() {
            <Self as CoreController>::pend_service_call()
        } else {
            multicore::ring(core as usize)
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

    /// On core 1, reports the core alive to core 0's `launch_core1`: the
    /// kernel calls this once the core's scheduler is published.
    unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
        if core_id() == 1 {
            multicore::signal_core1_alive();
        }
        // SAFETY: the caller's contract.
        unsafe { Xtensa::start_first_thread(idle_context) }
    }

    fn on_abort() -> ! {
        <Self as CoreController>::on_exit(134)
    }

    /// Reports the exit through semihosting while a debugger is attached,
    /// which services it; parks the core otherwise, with interrupts
    /// masked, where the next debugger connection finds it. Only the
    /// first caller reports: a semihosting `break` the debugger leaves
    /// unserviced parks in the debug exception vector. The debugger
    /// services core 0's semihosting alone: core 1 hands its exit to
    /// core 0 and parks.
    fn on_exit(exit_code: i32) -> ! {
        if core_id() != 0 {
            multicore::exit_through_core0(exit_code)
        }
        static EXITING: AtomicBool = AtomicBool::new(false);
        if !EXITING.swap(true, Ordering::Relaxed) {
            Xtensa::on_exit(exit_code)
        }
        scars_arch_xtensa::park()
    }

    fn on_fault(report: &::scars_khal::FaultReport<'_, Self>) -> ! {
        scars_arch_xtensa::report_fault(report);
        <Self as CoreController>::on_exit(report.error.code().exit_code())
    }

    fn on_idle() {
        Xtensa::on_idle();
    }

    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        // SAFETY: the caller's contract.
        unsafe { Xtensa::syscall(id, arg0, arg1, arg2) }
    }

    fn current_thread_context() -> *const Self::Context {
        Xtensa::current_thread_context()
    }

    unsafe fn set_current_thread_context(context: *const Self::Context) {
        // SAFETY: the caller's contract.
        unsafe { Xtensa::set_current_thread_context(context) }
    }

    fn pend_service_call() {
        Xtensa::pend_service_call()
    }

    fn clear_service_call() {
        Xtensa::clear_service_call()
    }
}

pub struct InterruptClaim {
    interrupt_number: u16,
    level: u32,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number
    }
}

impl InterruptController for Esp32S3 {
    /// Priorities 0, 1 and 2 run at levels 1, 2 and 3, the levels below
    /// EXCMLEVEL, whose handlers may take window exceptions.
    const MAX_INTERRUPT_PRIORITY: usize = 2;
    /// A scars interrupt number is a peripheral interrupt source, which
    /// the matrix routes to the CPU line of its priority.
    const MAX_INTERRUPT_NUMBER: usize = INTR_SOURCE_COUNT - 1;
    /// The kernel alarms' sources and the doorbells'.
    const KERNEL_INTERRUPTS: &'static [u16] = &[
        SYSTIMER_TARGET0_SOURCE,
        SYSTIMER_TARGET1_SOURCE,
        multicore::DOORBELL_SOURCES[0],
        multicore::DOORBELL_SOURCES[1],
    ];
    type InterruptClaim = InterruptClaim;

    #[inline(always)]
    fn get_interrupt_priority(interrupt_number: u16) -> u8 {
        Self::check_source(interrupt_number);
        PRIORITY[interrupt_number as usize].load(Ordering::Relaxed)
    }

    /// Moves a source the calling core routes to its new priority's line.
    unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        Self::check_source(interrupt_number);
        assert!(
            prio as usize <= Self::MAX_INTERRUPT_PRIORITY,
            "ESP32-S3 interrupt priorities are 0 to 2"
        );
        let core = core_id();
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let previous = PRIORITY[interrupt_number as usize].swap(prio, Ordering::Relaxed);
        if Self::is_routed(core, previous as usize, interrupt_number) {
            Self::set_routed(core, previous as usize, interrupt_number, false);
            Self::set_routed(core, prio as usize, interrupt_number, true);
            write_map(core, interrupt_number, PRIORITY_LINES[prio as usize]);
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
        previous
    }

    /// The threshold `release_local_lock` restores while the lock is
    /// held, and PS's INTLEVEL otherwise.
    #[inline(always)]
    fn get_interrupt_threshold() -> Option<u8> {
        let core = core_id();
        scars_arch_xtensa::get_interrupt_threshold(&LOCAL_LOCK_DEPTH[core], &LOCAL_LOCK_SAVED[core])
    }

    /// The service call and the kernel alarm run at the lowest priority:
    /// the service call at INTLEVEL 0, the alarm on a level-1 line. A
    /// threshold lowered to `None` outside the local lock takes a
    /// service call a thread requested.
    #[inline(always)]
    unsafe fn set_interrupt_threshold(threshold: Option<u8>) {
        let core = core_id();
        scars_arch_xtensa::set_interrupt_threshold(
            threshold,
            &LOCAL_LOCK_DEPTH[core],
            &LOCAL_LOCK_SAVED[core],
        )
    }

    /// Claims the source the dispatch of the trap's level found
    /// asserted. The trap runs at the level of the source's priority,
    /// which masks that priority and every lower one.
    unsafe fn claim_interrupt() -> Self::InterruptClaim {
        let level = scars_arch_xtensa::intlevel();
        let interrupt_number = DISPATCHED[core_id()][level as usize - 1].load(Ordering::Relaxed);
        InterruptClaim {
            interrupt_number,
            level,
        }
    }

    /// Returns INTLEVEL to the level the claim was taken at.
    unsafe fn complete_interrupt(claim: Self::InterruptClaim) {
        scars_arch_xtensa::restore_interrupts(claim.level);
    }

    /// Routes the source to the line of its priority on the calling
    /// core.
    fn enable_interrupt(interrupt_number: u16) {
        Self::check_source(interrupt_number);
        let core = core_id();
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let prio = PRIORITY[interrupt_number as usize].load(Ordering::Relaxed) as usize;
        Self::set_routed(core, prio, interrupt_number, true);
        write_map(core, interrupt_number, PRIORITY_LINES[prio]);
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }

    /// Disconnects the source from the calling core.
    fn disable_interrupt(interrupt_number: u16) {
        Self::check_source(interrupt_number);
        let core = core_id();
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        write_map(core, interrupt_number, DISABLED_LINE);
        for prio in 0..PRIORITY_LINES.len() {
            Self::set_routed(core, prio, interrupt_number, false);
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }

    #[inline(always)]
    fn interrupt_status() -> bool {
        scars_arch_xtensa::interrupt_status()
    }

    #[inline(always)]
    unsafe fn acquire_local_lock() {
        let core = core_id();
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe {
            scars_arch_xtensa::acquire_local_lock(&LOCAL_LOCK_DEPTH[core], &LOCAL_LOCK_SAVED[core])
        }
    }

    /// The last release lowers INTLEVEL, which takes a service call a
    /// thread requested under the lock.
    #[inline(always)]
    unsafe fn release_local_lock() {
        let core = core_id();
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe {
            scars_arch_xtensa::release_local_lock(&LOCAL_LOCK_DEPTH[core], &LOCAL_LOCK_SAVED[core])
        }
    }

    #[inline(always)]
    fn local_lock_depth() -> u32 {
        // Relaxed: written by this core alone.
        LOCAL_LOCK_DEPTH[core_id()].load(Ordering::Relaxed)
    }
}

scars_khal::critical_section_impl!(Esp32S3);
scars_khal::idle_thread_hooks!(Esp32S3; 0, 1);

impl AlarmClockController for Esp32S3 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;
    /// The priority of `KERNEL_LINE`, the alarm's line.
    const ALARM_PRIORITY: u8 = 0;

    /// Latched read: trigger an update, wait for the capture, then read
    /// the halves. `LO` is re-read to catch a capture landing between
    /// the two loads (TRM §11.5.1), the other core's included.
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

    /// Loads the calling core's comparator. The comparator is stopped
    /// around each load of a target, so a deadline that has passed alarms
    /// when it runs again.
    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // Saturated at the comparator's last tick: a target past 52 bits
        // keeps its low bits alone, an earlier tick, which alarms at once.
        let target = at.unwrap_or(u64::MAX).min(SYSTIMER_MAX_TICKS);
        let comparator = core_id();
        // Interrupts masked against the alarm trap's clear of the
        // comparator's interrupt, outside the local lock's count: the
        // section releases every local lock it takes.
        let level = scars_arch_xtensa::mask_interrupts();
        // `SYSTIMER_LOCK`, against the other core's `set_wakeup`.
        while SYSTIMER_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let systimer = Self::systimer();
        systimer
            .conf()
            .modify(|r, w| unsafe { w.bits(r.bits() & !target_work_en(comparator)) });
        // The previous target's alarm stays raised until cleared, and
        // the comparator raises no other while it is.
        systimer
            .int_clr()
            .write(|w| unsafe { w.bits(1 << comparator) });
        systimer
            .trgt(comparator)
            .lo()
            .write(|w| unsafe { w.bits(target as u32) });
        systimer
            .trgt(comparator)
            .hi()
            .write(|w| unsafe { w.bits((target >> 32) as u32) });
        systimer.comp_load(comparator).write(|w| w.load().set_bit());
        systimer
            .conf()
            .modify(|r, w| unsafe { w.bits(r.bits() | target_work_en(comparator)) });
        SYSTIMER_LOCK.store(false, Ordering::Release);
        scars_arch_xtensa::restore_interrupts(level);
    }
}

impl Esp32S3 {
    /// Dispatch the interrupt of `priority`'s line asserting a source the
    /// calling core routes there, to the kernel's handler.
    ///
    /// # Safety
    /// From the trap handler, at the level of `priority`.
    unsafe fn dispatch_priority(priority: usize) {
        use scars_khal::callbacks::KernelCallbacks;
        let core = core_id();
        if let Some(source) = Self::asserted_source(core, priority) {
            DISPATCHED[core][priority].store(source, Ordering::Relaxed);
            // SAFETY: the caller's contract; the claim reads the source.
            unsafe { Self::kernel_interrupt_handler() };
        }
    }
}

/// Trap handler of every level, which `vectors.S` calls with the trap's
/// frame and level, the frame's `EXCCAUSE`, and whether the trap
/// interrupted a thread (`outermost` non-zero). A trap returning to a
/// thread runs the requested service call last.
#[unsafe(no_mangle)]
extern "C" fn kernel_trap_handler(
    frame: *mut XtensaTrapFrame,
    level: u32,
    exccause: u32,
    outermost: u32,
) {
    // SAFETY: `vectors.S` passes the trap's own frame, and calls at the
    // trap's level.
    unsafe {
        if level == 1 && exccause != scars_arch_xtensa::LEVEL1_INTERRUPT_CAUSE {
            scars_arch_xtensa::dispatch_exception(&mut *frame, exccause);
        } else {
            let lines = scars_arch_xtensa::pending_lines() & scars_arch_xtensa::enabled_lines();
            if level == 1 {
                // The software interrupt carries a thread's request of the
                // service call, which the exit runs.
                if lines & 1 << SOFTWARE_LINE != 0 {
                    scars_arch_xtensa::clear_lines(1 << SOFTWARE_LINE);
                }
                if lines & 1 << KERNEL_LINE != 0 {
                    let core = core_id();
                    // The comparator's alarm is level-type: it holds the
                    // line asserted until acknowledged at the source (TRM
                    // §11.4.4), which this path does before requesting
                    // the kernel alarm.
                    let systimer = Esp32S3::systimer();
                    if systimer.int_st().read().bits() & 1 << core != 0 {
                        systimer.int_clr().write(|w| w.bits(1 << core));
                        scars_arch_xtensa::request_alarm();
                    }
                    // The doorbell: the other core queued work for this
                    // one, or, on core 0, handed over its exit.
                    if multicore::rung(core) {
                        multicore::clear(core);
                        if core == 0 {
                            multicore::exit_if_requested();
                        }
                        scars_arch_xtensa::request_service_call();
                    }
                }
            }
            let priority = level as usize - 1;
            if lines & 1 << PRIORITY_LINES[priority] != 0 {
                Esp32S3::dispatch_priority(priority);
            }
        }
        scars_arch_xtensa::run_service_call_at_trap_exit(outermost != 0);
    }
}

/// Entry point that `start.S` calls once the watchdogs are off and the
/// windows, vectors and .bss are set up.
#[unsafe(no_mangle)]
pub extern "C" fn init() {
    // SAFETY: the default core's entry point runs once, and `init`
    // brings up the hardware ahead of `start_kernel`.
    unsafe {
        Esp32S3::init();
        Esp32S3::start_kernel();
    }
}

pub type HAL = Esp32S3;
