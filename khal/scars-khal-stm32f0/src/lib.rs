#![no_std]
#![feature(linkage)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m_rt::entry;
pub use defmt::println;
use defmt_rtt as _;
use portable_atomic::AtomicU64;
use scars_arch_cortex_m0::{
    CURRENT_THREAD_CONTEXT, impl_core_controller, init_kernel_priorities, nvic,
};
use scars_khal::*;

pub use stm32f0::*;

#[cfg(feature = "stm32f0x1")]
pub use stm32f0::stm32f0x1 as pac;

pub use pac::{Interrupt, Peripherals};

const PRIO_BITS: u8 = pac::NVIC_PRIO_BITS;

defmt::timestamp!("{=u32:us}", 0);

/// Ends the run with exit code 1.
#[defmt::panic_handler]
fn defmt_panic() -> ! {
    scars_arch_cortex_m0::on_exit(1)
}

/// The frequencies of the clock tree `_scars_configure_clocks` brought
/// up. `setup_clock` derives the kernel timer's prescaler from
/// `pclk_timer`.
#[derive(Copy, Clone, Debug)]
pub struct ClockFrequencies {
    pub sysclk: u32,
    pub hclk: u32,
    pub pclk: u32,
    /// APB timer clock: equals `pclk` when APB prescaler is /1, else
    /// `pclk * 2`. The F0 family has a single APB (no APB1/APB2 split).
    pub pclk_timer: u32,
}

/// The alarm's target tick, which `set_wakeup` writes; `u64::MAX` with
/// no alarm set and after the TIM2 interrupt runs the kernel alarm. A
/// CC1 match runs the alarm once the clock has reached it.
static WAKEUP_TARGET: AtomicU64 = AtomicU64::new(u64::MAX);

pub struct STM32F0 {
    frequencies: ClockFrequencies,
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

/// The reset clock tree: SYSCLK on the 8 MHz HSI, no PLL, AHB and APB
/// at /1, so PCLK and the APB timers run at 8 MHz.
pub fn configure_default_clocks() -> ClockFrequencies {
    ClockFrequencies {
        sysclk: 8_000_000,
        hclk: 8_000_000,
        pclk: 8_000_000,
        pclk_timer: 8_000_000,
    }
}

impl STM32F0 {
    /// Chains TIM2 (32-bit, `TIMER_FREQ_HZ`) into TIM3 (16-bit) as a
    /// 48-bit monotonic counter: TIM2 emits its update event on TRGO,
    /// which TIM3 takes on ITR1 and counts in external clock mode 1.
    /// The counter wraps after 2^48 ticks. Raises `ClockError::TimerClock`
    /// when the APB timer clock does not divide to `TIMER_FREQ_HZ` through
    /// TIM2's 16-bit prescaler.
    fn setup_clock(&mut self) {
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim3 = unsafe { &*pac::TIM3::ptr() };

        // TIM2 ticks at pclk_timer / (PSC + 1).
        let divider =
            clock::timer_divider(self.frequencies.pclk_timer as u64, TIMER_FREQ_HZ, 1 << 16);
        tim2.psc().write(|w| w.psc().set((divider - 1) as u16));
        tim2.arr().write(|w| w.arr().set(u32::MAX));
        // Loads the prescaler. TIM3 counts no trigger before its slave
        // mode is set.
        tim2.egr().write(|w| w.ug().set_bit());

        tim2.cr2().modify(|_r, w| w.mms().update());
        tim2.dier().write(|w| w.cc1ie().set_bit());

        tim3.smcr().write(|w| w.sms().ext_clock_mode().ts().itr1());
        tim3.cr1().modify(|_r, w| w.cen().set_bit());
        tim2.cr1().modify(|_r, w| w.cen().set_bit());
    }
}

impl HardwareAbstractionLayer for STM32F0 {
    const NAME: &'static str = "STM32F0";
}

impl STM32F0 {
    /// Bring up the hardware the kernel takes and write the khal's
    /// instance.
    ///
    /// # Safety
    /// Called once, by the entry point of the default core, ahead of
    /// `start_kernel`.
    unsafe fn init() {
        let cortex_m::Peripherals { mut SCB, .. } = unsafe { cortex_m::Peripherals::steal() };

        let frequencies = _scars_configure_clocks();

        let rcc = unsafe { &*pac::RCC::ptr() };
        rcc.apb1enr()
            .modify(|_, w| w.tim2en().set_bit().tim3en().set_bit());

        nvic::enable(pac::Interrupt::TIM2 as u16);

        // Pin every kernel-owned exception (SVCall, PendSV) and the
        // kernel-timer IRQ to the lowest NVIC priority. Higher levels
        // are reserved for user IRQs.
        init_kernel_priorities(&mut SCB);

        let mut hal = STM32F0 { frequencies };
        hal.setup_clock();

        unsafe {
            // SAFETY: TIM2 is the kernel alarm's line, in
            // `KERNEL_INTERRUPTS`, which no handler is attached to.
            <Self as InterruptController>::set_interrupt_priority(
                pac::Interrupt::TIM2 as u16,
                <Self as AlarmClockController>::ALARM_PRIORITY,
            );
        }
    }
}

/// The kernel timer's tick rate, which the kernel reads as
/// `TICK_FREQ_HZ`. `SCARS_TIMER_FREQ_HZ` in the build environment, a board
/// manifest's `[env]` or an application's `.cargo/config.toml`, replaces
/// the default 1 MHz.
pub const TIMER_FREQ_HZ: u64 = match option_env!("SCARS_TIMER_FREQ_HZ") {
    Some(hz) => clock::parse_timer_freq_hz(hz),
    None => 1_000_000,
};

pub struct InterruptClaim {
    interrupt_number: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number as u16
    }
}

impl InterruptController for STM32F0 {
    const MAX_INTERRUPT_PRIORITY: usize = nvic::Nvic::<PRIO_BITS>::MAX_INTERRUPT_PRIORITY as usize;
    const MAX_INTERRUPT_NUMBER: usize = MAX_INTERRUPT_NUMBER;
    /// TIM2, the kernel alarm's line.
    const KERNEL_INTERRUPTS: &'static [u16] = &[pac::Interrupt::TIM2 as u16];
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
        nvic::Nvic::<PRIO_BITS>::set_threshold(threshold, &LOCAL_LOCK_DEPTH)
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

scars_khal::critical_section_impl!(STM32F0);
scars_khal::idle_thread_hooks!(STM32F0; 0);

// STM32F051 interrupt count fits under 32; round up for safety.
const MAX_INTERRUPT_NUMBER: usize = 32;

/// Read the 48-bit monotonic tick: TIM3, TIM2 and TIM3 again, repeated
/// on a TIM3 change; an unchanged TIM3 places TIM2's count in its
/// window. Correct for any length of interrupt masking.
#[inline]
fn read_ticks() -> u64 {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    let tim3 = unsafe { &*pac::TIM3::ptr() };
    loop {
        let high = tim3.cnt().read().cnt().bits();
        let low = tim2.cnt().read().cnt().bits();
        if tim3.cnt().read().cnt().bits() == high {
            return ((high as u64) << 32) | low as u64;
        }
    }
}

impl AlarmClockController for STM32F0 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;
    /// The priority `init` gives TIM2, the alarm's line.
    const ALARM_PRIORITY: u8 = 0;

    #[inline(always)]
    fn clock_ticks() -> u64 {
        read_ticks()
    }

    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // Interrupts masked against the TIM2 interrupt's clear of CC1IF and
        // read of `WAKEUP_TARGET`, outside the local lock's count: the
        // section releases every local lock it takes and sets no threshold,
        // which shares PRIMASK.
        let was_enabled = nvic::mask_interrupts();
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        match at {
            None => {
                tim2.dier().modify(|_, w| w.cc1ie().clear_bit());
                tim2.sr().modify(|_, w| w.cc1if().clear_bit());
                WAKEUP_TARGET.store(u64::MAX, Ordering::Release);
            }
            Some(target) => {
                // Bits 48 and up have no counter: a target past the
                // counter's last tick waits for that tick, after every
                // target the counter reaches.
                let target = target.min((1 << 48) - 1);
                WAKEUP_TARGET.store(target, Ordering::Release);
                tim2.ccr1().write(|w| w.ccr().set(target as u32));
                // Drop any stale CC1IF latch from a match that fired
                // while CC1IE was masked, so re-enabling below does not
                // immediately dispatch a non-current wakeup.
                tim2.sr().modify(|_, w| w.cc1if().clear_bit());
                tim2.dier().modify(|_, w| w.cc1ie().set_bit());
                if read_ticks() >= target {
                    tim2.egr().write(|w| w.cc1g().set_bit());
                }
            }
        }
        nvic::restore_interrupts(was_enabled);
    }
}

impl_core_controller!(STM32F0, on_idle = scars_arch_cortex_m0::on_idle_active());

unsafe impl Sync for STM32F0 {}

unsafe extern "Rust" {
    fn _kernel_wakeup_handler();
}

/// Rust half of the TIM2 IRQ. A CC1 match runs the kernel alarm once the
/// 48-bit clock has reached `WAKEUP_TARGET`; a match in an earlier TIM2
/// window returns.
#[unsafe(no_mangle)]
extern "C" fn _scars_stm32f0_tim2_irq() {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    let sr = tim2.sr().read();

    if sr.cc1if().bit_is_set() {
        tim2.sr().modify(|_, w| w.cc1if().clear_bit());
        let now = read_ticks();
        let target = WAKEUP_TARGET.load(Ordering::Acquire);
        if now >= target {
            WAKEUP_TARGET.store(u64::MAX, Ordering::Release);
            unsafe { _kernel_wakeup_handler() };
        }
    }
}

/// TIM2 IRQ trampoline — ARMv6-M variant. Calls the Rust handler and
/// then tail-jumps to `_switch_context` with the (possibly-updated)
/// CURRENT_THREAD_CONTEXT so a freshly-readied thread can take over
/// without bouncing through PendSV.
#[unsafe(naked)]
#[unsafe(export_name = "TIM2")]
#[unsafe(link_section = ".TIM2.user")]
pub unsafe extern "C" fn tim2() {
    core::arch::naked_asm!(
        "ldr    r0, ={ctx}",
        "ldr    r0, [r0]",
        "mov    r1, lr",
        "push   {{r0, r1}}",
        "bl     _scars_stm32f0_tim2_irq",
        "pop    {{r0, r1}}",
        "mov    lr, r1",
        "ldr    r1, ={ctx}",
        "ldr    r1, [r1]",
        "b      _switch_context",
        ctx = sym CURRENT_THREAD_CONTEXT,
    );
}

#[entry]
fn init() -> ! {
    // SAFETY: the default core's entry point runs once, and `init`
    // brings up the hardware ahead of `start_kernel`.
    unsafe {
        STM32F0::init();
        STM32F0::start_kernel();
    }
}

pub type HAL = STM32F0;
