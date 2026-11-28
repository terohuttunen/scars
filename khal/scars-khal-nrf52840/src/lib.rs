#![no_std]
#![feature(linkage)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m_rt::entry;
pub use defmt::println;
use defmt_rtt as _;
use portable_atomic::AtomicU64;
use scars_arch_cortex_m::{impl_core_controller, init_pendsv_priority, nvic};
use scars_khal::*;

pub use nrf52840_pac as pac;
pub use pac::{Interrupt, Peripherals};

const PRIO_BITS: u8 = pac::NVIC_PRIO_BITS;

defmt::timestamp!("{=u32:us}", 0);

/// Ends the run with exit code 1.
#[defmt::panic_handler]
fn defmt_panic() -> ! {
    scars_arch_cortex_m::on_exit(1)
}

/// The kernel timer's tick rate, which the kernel reads as
/// `TICK_FREQ_HZ`. `SCARS_TIMER_FREQ_HZ` in the build environment, a board
/// manifest's `[env]` or an application's `.cargo/config.toml`, replaces
/// the default 1 MHz.
pub const TIMER_FREQ_HZ: u64 = match option_env!("SCARS_TIMER_FREQ_HZ") {
    Some(hz) => clock::parse_timer_freq_hz(hz),
    None => 1_000_000,
};

/// The largest exponent of TIMER1's PRESCALER, which divides PCLK16M by
/// `2^PRESCALER`.
const MAX_PRESCALER: u32 = 9;

/// The PPI channel from TIMER1's COMPARE[2], its wrap to 0, to TIMER2's
/// COUNT task.
const PPI_WRAP: usize = 18;
/// The PPI channel from TIMER1's COMPARE[3], its count reaching 2^31, to
/// TIMER2's COUNT task.
const PPI_HALF: usize = 19;

/// The alarm's target tick, which `set_wakeup` writes; `u64::MAX` with
/// no alarm set and after the TIMER1 interrupt runs the kernel alarm.
/// A COMPARE[0] match runs the alarm once the clock has reached it.
static WAKEUP_TARGET: AtomicU64 = AtomicU64::new(u64::MAX);

/// The frequencies of the clock tree `_scars_configure_clocks` brought
/// up. `setup_clock` derives TIMER1's prescaler from `pclk16m`.
#[derive(Copy, Clone, Debug)]
pub struct ClockFrequencies {
    /// PCLK16M, the TIMERs' base clock, HFCLK / 4.
    pub pclk16m: u32,
}

pub struct NRF52840 {
    frequencies: ClockFrequencies,
}

impl HardwareAbstractionLayer for NRF52840 {
    const NAME: &'static str = "nRF52840";
}

/// Bring up the clock tree and report its frequencies. `init` calls it
/// before the kernel starts: no kernel API is available. The default runs
/// `configure_default_clocks`; an application replaces it for its board
/// with a `#[scars::configure_clocks]` function, which exports this
/// symbol.
#[linkage = "weak"]
#[unsafe(no_mangle)]
pub fn _scars_configure_clocks() -> ClockFrequencies {
    configure_default_clocks()
}

/// HFCLK on the 32 MHz crystal oscillator: the core at 64 MHz and
/// PCLK16M at 16 MHz. A hook that does not start the crystal leaves HFCLK
/// on the internal oscillator, HFINT, at the same frequencies. Waits for
/// the crystal oscillator to start without bound.
pub fn configure_default_clocks() -> ClockFrequencies {
    // SAFETY: the khal's `init` runs the hook alone, ahead of the kernel;
    // nothing else reaches CLOCK.
    let clock = unsafe { &*pac::CLOCK::ptr() };
    clock
        .events_hfclkstarted
        .write(|w| w.events_hfclkstarted().clear_bit());
    clock
        .tasks_hfclkstart
        .write(|w| w.tasks_hfclkstart().set_bit());
    while clock.events_hfclkstarted.read().bits() == 0 {}
    clock
        .events_hfclkstarted
        .write(|w| w.events_hfclkstarted().clear_bit());
    ClockFrequencies {
        pclk16m: 16_000_000,
    }
}

/// FICR.INFO.VARIANT: the part variant in four ASCII characters, the
/// build code third (`AAF0` is build code F).
const FICR_INFO_VARIANT: *const u32 = 0x1000_0104 as *const u32;
/// UICR.APPROTECT, read by the hardware at reset.
const UICR_APPROTECT: *mut u32 = 0x1000_1208 as *mut u32;
/// APPROTECT.DISABLE of build code F and later.
const APPROTECT_DISABLE: *mut u32 = 0x4000_0558 as *mut u32;
/// `HwDisabled` in UICR.APPROTECT, `SwDisable` in APPROTECT.DISABLE.
const APPROTECT_OPEN: u32 = 0x5A;
/// The value of an erased UICR word.
const UICR_ERASED: u32 = 0xFFFF_FFFF;

impl NRF52840 {
    /// Keep the debug access port open. A chip of build code F or later
    /// closes the port at every hard reset (pin, power-on, brownout,
    /// watchdog, wake from System OFF) unless UICR.APPROTECT holds
    /// `HwDisabled` and the firmware writes `SwDisable` to
    /// APPROTECT.DISABLE; APPROTECT.DISABLE keeps its value through a soft
    /// reset. An erased UICR.APPROTECT is written to `HwDisabled`, which the
    /// next reset of any kind loads; a value other than erased stays.
    /// Earlier build codes keep the port open unless UICR.APPROTECT enables
    /// the protection.
    ///
    /// # Safety
    /// Called by `init` alone: NVMC is idle, and nothing else writes UICR.
    unsafe fn keep_debug_port_open() {
        // SAFETY: FICR, UICR and APPROTECT are the chip's fixed addresses;
        // the FICR and UICR reads have no side effect.
        unsafe {
            let build_code = (FICR_INFO_VARIANT.read_volatile() >> 8) as u8;
            if build_code < b'F' {
                return;
            }
            if UICR_APPROTECT.read_volatile() == UICR_ERASED {
                write_uicr(UICR_APPROTECT, APPROTECT_OPEN);
            }
            APPROTECT_DISABLE.write_volatile(APPROTECT_OPEN);
        }
    }

    /// Set up TIMER1 and TIMER2 as a 63-bit monotonic clock at
    /// `TIMER_FREQ_HZ`, from any state a bootloader or the clock hook left
    /// them and the two PPI channels in. TIMER1 counts ticks in 32 bits;
    /// COMPARE[2] at 0 and COMPARE[3] at 2^31 trigger TIMER2's COUNT task
    /// through `PPI_WRAP` and `PPI_HALF`, so TIMER2 counts TIMER1's
    /// half-wraps. TIMER1's COMPARE[0] is the alarm, its interrupt off
    /// until `set_wakeup`; CC[1] of TIMER1 and CC[0] of TIMER2 take the
    /// captures `read_ticks` reads. Raises `ClockError::TimerClock` when
    /// PCLK16M is not a multiple of `TIMER_FREQ_HZ` or the divider is past
    /// 512, and `ClockError::TimerPrescaler` when the divider is not a
    /// power of two.
    fn setup_clock(&self) {
        let prescaler = clock::timer_prescaler(
            self.frequencies.pclk16m as u64,
            TIMER_FREQ_HZ,
            MAX_PRESCALER,
        );
        // SAFETY: `init` runs alone, ahead of the kernel; nothing else
        // reaches TIMER1, TIMER2 or the two PPI channels.
        let (timer1, timer2, ppi) = unsafe {
            (
                &*pac::TIMER1::ptr(),
                &*pac::TIMER2::ptr(),
                &*pac::PPI::ptr(),
            )
        };

        // BITMODE and PRESCALER take a write only while the TIMER is
        // stopped. The channels stay off while their endpoints change, so no
        // event reaches a task between the two writes. A SHORTS bit left set
        // would clear or stop a TIMER on its own events.
        timer1.tasks_stop.write(|w| w.tasks_stop().set_bit());
        timer2.tasks_stop.write(|w| w.tasks_stop().set_bit());
        ppi.chenclr
            .write(|w| unsafe { w.bits(1 << PPI_WRAP | 1 << PPI_HALF) });
        for timer in [timer1, timer2] {
            timer.intenclr.write(|w| {
                w.compare0().clear().compare1().clear();
                w.compare2().clear().compare3().clear()
            });
            timer.shorts.reset();
        }

        timer2.mode.write(|w| w.mode().counter());
        timer2.bitmode.write(|w| w.bitmode()._32bit());
        timer2.tasks_clear.write(|w| w.tasks_clear().set_bit());
        timer2.tasks_start.write(|w| w.tasks_start().set_bit());

        timer1.mode.write(|w| w.mode().timer());
        timer1.bitmode.write(|w| w.bitmode()._32bit());
        timer1
            .prescaler
            .write(|w| unsafe { w.prescaler().bits(prescaler as u8) });
        // A COMPARE event fires when the count steps onto CC: at 0 on the
        // wrap, never at the CLEAR task's 0.
        timer1.cc[2].write(|w| unsafe { w.bits(0) });
        timer1.cc[3].write(|w| unsafe { w.bits(1 << 31) });

        let count_task = timer2.tasks_count.as_ptr() as u32;
        ppi.ch[PPI_WRAP]
            .eep
            .write(|w| unsafe { w.bits(timer1.events_compare[2].as_ptr() as u32) });
        ppi.ch[PPI_WRAP]
            .tep
            .write(|w| unsafe { w.bits(count_task) });
        ppi.ch[PPI_HALF]
            .eep
            .write(|w| unsafe { w.bits(timer1.events_compare[3].as_ptr() as u32) });
        ppi.ch[PPI_HALF]
            .tep
            .write(|w| unsafe { w.bits(count_task) });
        ppi.chenset
            .write(|w| unsafe { w.bits(1 << PPI_WRAP | 1 << PPI_HALF) });

        timer1.tasks_clear.write(|w| w.tasks_clear().set_bit());
        timer1.tasks_start.write(|w| w.tasks_start().set_bit());
    }

    /// Bring up the hardware the kernel takes.
    ///
    /// # Safety
    /// Called once, by the entry point of the default core, ahead of
    /// `start_kernel`.
    unsafe fn init() {
        let cortex_m::Peripherals { mut SCB, .. } = unsafe { cortex_m::Peripherals::steal() };

        // SAFETY: the caller's contract: `init` runs alone.
        unsafe { Self::keep_debug_port_open() };

        // SAFETY: `init` runs alone; the instruction cache holds flash
        // contents alone.
        let nvmc = unsafe { &*pac::NVMC::ptr() };
        nvmc.icachecnf.write(|w| w.cacheen().enabled());

        let frequencies = _scars_configure_clocks();
        init_pendsv_priority(&mut SCB);
        let hal = NRF52840 { frequencies };
        hal.setup_clock();

        unsafe {
            // SAFETY: TIMER1 is the kernel alarm's line, in
            // `KERNEL_INTERRUPTS`, which no handler is attached to.
            <Self as InterruptController>::set_interrupt_priority(
                Interrupt::TIMER1 as u16,
                <Self as AlarmClockController>::ALARM_PRIORITY,
            );
        }
        nvic::enable(Interrupt::TIMER1 as u16);
    }
}

/// Write `value` to the UICR word at `address` through NVMC, waiting for
/// each step without bound. Clears bits alone: a bit at 0 stays 0.
///
/// # Safety
/// `address` is a UICR word, and nothing else drives NVMC.
unsafe fn write_uicr(address: *mut u32, value: u32) {
    // SAFETY: NVMC is the chip's fixed address; the caller's contract
    // gives this call NVMC alone.
    let nvmc = unsafe { &*pac::NVMC::ptr() };
    nvmc.config.write(|w| w.wen().wen());
    while nvmc.ready.read().ready().is_busy() {}
    // SAFETY: the caller's contract: a UICR word, writable with
    // CONFIG.WEN set.
    unsafe { address.write_volatile(value) };
    cortex_m::asm::dsb();
    while nvmc.ready.read().ready().is_busy() {}
    nvmc.config.write(|w| w.wen().ren());
    while nvmc.ready.read().ready().is_busy() {}
}

pub struct InterruptClaim {
    interrupt_number: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number as u16
    }
}

impl InterruptController for NRF52840 {
    const MAX_INTERRUPT_PRIORITY: usize = nvic::Nvic::<PRIO_BITS>::MAX_INTERRUPT_PRIORITY as usize;
    const MAX_INTERRUPT_NUMBER: usize = MAX_INTERRUPT_NUMBER;
    /// TIMER1, the kernel alarm's line.
    const KERNEL_INTERRUPTS: &'static [u16] = &[Interrupt::TIMER1 as u16];
    type InterruptClaim = InterruptClaim;

    #[inline]
    fn get_interrupt_priority(interrupt_number: u16) -> u8 {
        nvic::Nvic::<PRIO_BITS>::get_priority(interrupt_number)
    }

    #[inline]
    unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        nvic::Nvic::<PRIO_BITS>::set_priority(interrupt_number, prio)
    }

    #[inline]
    fn get_interrupt_threshold() -> Option<u8> {
        nvic::Nvic::<PRIO_BITS>::get_threshold()
    }

    #[inline]
    unsafe fn set_interrupt_threshold(threshold: Option<u8>) {
        nvic::Nvic::<PRIO_BITS>::set_threshold(threshold)
    }

    unsafe fn claim_interrupt() -> Self::InterruptClaim {
        InterruptClaim {
            interrupt_number: nvic::active_irq() as u8,
        }
    }

    /// Exception return ends the claim. A pend made while the handler
    /// ran stays set, and the interrupt is taken again.
    unsafe fn complete_interrupt(_claim: Self::InterruptClaim) {}

    fn enable_interrupt(interrupt_number: u16) {
        nvic::enable(interrupt_number);
    }

    fn disable_interrupt(interrupt_number: u16) {
        nvic::disable(interrupt_number);
    }

    #[inline(always)]
    fn interrupt_status() -> bool {
        nvic::interrupts_enabled()
    }

    #[inline(always)]
    unsafe fn acquire_local_lock() {
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe { nvic::acquire_local_lock(&LOCAL_LOCK_DEPTH, &LOCAL_LOCK_SAVED) }
    }

    #[inline(always)]
    unsafe fn release_local_lock() {
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe { nvic::release_local_lock(&LOCAL_LOCK_DEPTH, &LOCAL_LOCK_SAVED) }
    }

    #[inline(always)]
    fn local_lock_depth() -> u32 {
        // Relaxed: written by this core alone.
        LOCAL_LOCK_DEPTH.load(Ordering::Relaxed)
    }
}

/// Local-lock nesting of the core, counted by `acquire_local_lock` and
/// `release_local_lock`.
static LOCAL_LOCK_DEPTH: AtomicU32 = AtomicU32::new(0);

/// Whether interrupts were enabled at the outermost `acquire_local_lock`.
static LOCAL_LOCK_SAVED: AtomicBool = AtomicBool::new(false);

scars_khal::critical_section_impl!(NRF52840);
scars_khal::idle_thread_hooks!(NRF52840; 0);

/// The highest IRQ number, SPIM3's.
const MAX_INTERRUPT_NUMBER: usize = 47;

/// The tick of `halves` half-wraps of TIMER1 and its `count`. An even
/// `halves` puts `count` in the lower half of TIMER1's range, an odd one
/// in the upper half. A count in the other half is one half-wrap past
/// `halves`, and the XOR with the parity bit adds that half-wrap's 2^31.
#[inline(always)]
const fn ticks(halves: u32, count: u32) -> u64 {
    ((halves as u64) << 31) + (count ^ ((halves & 1) << 31)) as u64
}

/// Read the 63-bit monotonic tick: capture TIMER2's half-wrap count, then
/// TIMER1's count, with interrupts masked outside the local lock's
/// count. The mask holds the two captures a few cycles apart, so TIMER2
/// trails TIMER1 by at most the one half-wrap event in flight through
/// PPI, which `ticks` places. Correct for any length of interrupt
/// masking.
#[inline(always)]
fn read_ticks() -> u64 {
    // SAFETY: the TIMERs' fixed addresses; the captures write CC[1] of
    // TIMER1 and CC[0] of TIMER2, which `read_ticks` alone reads.
    let (timer1, timer2) = unsafe { (&*pac::TIMER1::ptr(), &*pac::TIMER2::ptr()) };
    // Interrupts masked against a preemption between the captures; the
    // section takes no local lock.
    let was_enabled = nvic::mask_interrupts();
    timer2.tasks_capture[0].write(|w| w.tasks_capture().set_bit());
    let halves = timer2.cc[0].read().bits();
    timer1.tasks_capture[1].write(|w| w.tasks_capture().set_bit());
    let count = timer1.cc[1].read().bits();
    nvic::restore_interrupts(was_enabled);
    ticks(halves, count)
}

impl AlarmClockController for NRF52840 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;
    /// The priority `init` gives TIMER1, the alarm's line.
    const ALARM_PRIORITY: u8 = 0;

    #[inline(always)]
    fn clock_ticks() -> u64 {
        read_ticks()
    }

    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // Interrupts masked against the TIMER1 interrupt's clear of
        // COMPARE[0] and read of `WAKEUP_TARGET`, outside the local lock's
        // count: the section releases every local lock it takes.
        let was_enabled = nvic::mask_interrupts();
        // SAFETY: TIMER1's fixed address; with interrupts masked, against
        // the TIMER1 interrupt's clear of COMPARE[0].
        let timer1 = unsafe { &*pac::TIMER1::ptr() };
        match at {
            None => {
                timer1.intenclr.write(|w| w.compare0().clear());
                timer1.events_compare[0].write(|w| w.events_compare().clear_bit());
                WAKEUP_TARGET.store(u64::MAX, Ordering::Release);
            }
            Some(target) => {
                // The clock wraps to 0 after 2^63 ticks: a target past
                // its last tick waits for that tick, after every target
                // the clock reaches.
                let target = target.min((1 << 63) - 1);
                WAKEUP_TARGET.store(target, Ordering::Release);
                // TIMER1 matches the target's low 32 bits once in each of
                // its wraps; the TIMER1 interrupt returns for a match
                // ahead of the target.
                timer1.cc[0].write(|w| unsafe { w.bits(target as u32) });
                // Drop a stale COMPARE[0] from a match ahead of this
                // target.
                timer1.events_compare[0].write(|w| w.events_compare().clear_bit());
                timer1.intenset.write(|w| w.compare0().set());
                // A target the clock has reached, its current tick
                // included, matched before the clear above or matches
                // next a wrap later: pend the interrupt for it.
                if read_ticks() >= target {
                    cortex_m::peripheral::NVIC::pend(Interrupt::TIMER1);
                }
            }
        }
        nvic::restore_interrupts(was_enabled);
    }
}

impl_core_controller!(NRF52840);

unsafe extern "Rust" {
    /// Kernel callback fired when the monotonic clock reaches the
    /// last `set_wakeup` target. Re-armed on each call.
    fn _kernel_wakeup_handler();
}

/// Rust half of the TIMER1 IRQ: runs the kernel alarm once the clock has
/// reached `WAKEUP_TARGET`, and returns otherwise. A COMPARE[0] match in
/// a wrap ahead of the target's, and a pend from `set_wakeup` or a stale
/// one, enter it alike.
///
/// The naked-ASM wrapper `timer1` loads `CURRENT_THREAD_CONTEXT` before
/// and after this returns and tail-jumps to `_switch_context`, so any
/// thread the wakeup made runnable can take over immediately.
#[unsafe(no_mangle)]
extern "C" fn _scars_nrf52840_timer1_irq() {
    // SAFETY: TIMER1's fixed address; the interrupt runs at the kernel's
    // level, against `set_wakeup`, which masks interrupts.
    let timer1 = unsafe { &*pac::TIMER1::ptr() };
    timer1.events_compare[0].write(|w| w.events_compare().clear_bit());
    // The read completes the clear before the exception return: a clear
    // still in the write buffer leaves TIMER1's interrupt line high,
    // which pends the IRQ again.
    let _ = timer1.events_compare[0].read();

    let now = read_ticks();
    let target = WAKEUP_TARGET.load(Ordering::Acquire);
    if now >= target {
        WAKEUP_TARGET.store(u64::MAX, Ordering::Release);
        unsafe { _kernel_wakeup_handler() };
    }
}

/// TIMER1 IRQ entry. Loads the outgoing thread context, dispatches to
/// `_scars_nrf52840_timer1_irq`, then reads the incoming context and
/// tail-jumps into `_switch_context`, so a newly-ready higher-priority
/// thread runs without a PendSV.
#[unsafe(naked)]
#[unsafe(export_name = "TIMER1")]
#[unsafe(link_section = ".TIMER1.user")]
pub unsafe extern "C" fn timer1() {
    core::arch::naked_asm!(
        // The slot is the `CURRENT_THREAD_CONTEXT` static that
        // `impl_core_controller!` emits in this crate. r4 caches the old
        // Context pointer across the handler (callee-saved by AAPCS);
        // r5/r6 pad the push to a 4-register, 8-byte-aligned frame.
        "push   {{r4, r5, r6, lr}}",
        "ldr    r4, ={slot}",
        "ldr    r4, [r4]",
        "bl     _scars_nrf52840_timer1_irq",
        "ldr    r0, ={slot}",
        "ldr    r1, [r0]",
        "mov    r0, r4",
        "pop    {{r4, r5, r6, lr}}",
        "b      _switch_context",
        slot = sym crate::CURRENT_THREAD_CONTEXT,
    );
}

#[entry]
fn init() -> ! {
    // SAFETY: the default core's entry point runs once, and `init`
    // brings up the hardware ahead of `start_kernel`.
    unsafe {
        NRF52840::init();
        NRF52840::start_kernel();
    }
}

pub type HAL = NRF52840;
