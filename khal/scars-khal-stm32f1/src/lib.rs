#![no_std]
#![feature(linkage)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m_rt::entry;
pub use defmt::println;
use defmt_rtt as _;
use portable_atomic::AtomicU64;
use scars_arch_cortex_m::{impl_core_controller, init_pendsv_priority, nvic};
use scars_khal::*;

pub use stm32f1::*;

#[cfg(feature = "stm32f103")]
pub use stm32f1::stm32f103 as pac;

pub use pac::{Interrupt, Peripherals};

const PRIO_BITS: u8 = pac::NVIC_PRIO_BITS;

defmt::timestamp!("{=u32:us}", 0);

/// Ends the run with exit code 1.
#[defmt::panic_handler]
fn defmt_panic() -> ! {
    scars_arch_cortex_m::on_exit(1)
}

/// The frequencies of the clock tree `_scars_configure_clocks` brought
/// up. `setup_clock` derives the kernel timer's prescaler from
/// `pclk1_timer`.
#[derive(Copy, Clone, Debug)]
pub struct ClockFrequencies {
    pub sysclk: u32,
    pub hclk: u32,
    pub pclk1: u32,
    /// APB1 timer clock: pclk1 * 2 when APB1 prescaler != 1, else pclk1.
    pub pclk1_timer: u32,
}

/// The alarm's target tick, which `set_wakeup` writes; `u64::MAX` with
/// no alarm set and after the TIM2 interrupt runs the kernel alarm. A
/// CC1 match runs the alarm once the clock has reached it.
static WAKEUP_TARGET: AtomicU64 = AtomicU64::new(u64::MAX);

pub struct STM32F1 {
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

/// The 8 MHz HSI / 2 × PLL 16 → 64 MHz SYSCLK, AHB /1, APB1 /2 (32 MHz,
/// timers 64 MHz), APB2 /1, 2 flash wait states with prefetch. HSI runs
/// on a Nucleo F1 whatever its ST-LINK MCO to HSE solder bridges.
pub fn configure_default_clocks() -> ClockFrequencies {
    let rcc = unsafe { &*pac::RCC::ptr() };
    let flash = unsafe { &*pac::FLASH::ptr() };

    // Two flash wait states for 48..72 MHz, enable prefetch.
    flash
        .acr()
        .modify(|_, w| unsafe { w.latency().bits(0b010).prftbe().set_bit() });

    // HSI is on after reset.
    rcc.cr().modify(|_, w| w.hsion().set_bit());
    while rcc.cr().read().hsirdy().bit_is_clear() {}

    // PLL: PLLSRC=0 selects HSI/2 = 4 MHz; PLLMUL ×16 = 64 MHz sysclk.
    rcc.cfgr().modify(|_, w| unsafe {
        w.pllsrc().clear_bit();
        w.pllmul().bits(0b1110);
        w.hpre().bits(0b0000);
        w.ppre1().bits(0b100);
        w.ppre2().bits(0b000)
    });

    rcc.cr().modify(|_, w| w.pllon().set_bit());
    while rcc.cr().read().pllrdy().bit_is_clear() {}

    rcc.cfgr().modify(|_, w| unsafe { w.sw().bits(0b10) });
    while rcc.cfgr().read().sws().bits() != 0b10 {}

    ClockFrequencies {
        sysclk: 64_000_000,
        hclk: 64_000_000,
        pclk1: 32_000_000,
        pclk1_timer: 64_000_000,
    }
}

impl STM32F1 {
    /// Chains TIM2 (`TIMER_FREQ_HZ`), TIM3 and TIM4, each 16-bit, as a
    /// 48-bit monotonic counter: TIM2 and TIM3 emit their update events
    /// on TRGO, which TIM3 takes on ITR1 and TIM4 on ITR2, each counting
    /// it in external clock mode 1. The counter wraps after 2^48 ticks.
    /// Raises `ClockError::TimerClock` when the APB1 timer clock does not
    /// divide to `TIMER_FREQ_HZ` through TIM2's 16-bit prescaler.
    fn setup_clock(&mut self) {
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim3 = unsafe { &*pac::TIM3::ptr() };
        let tim4 = unsafe { &*pac::TIM4::ptr() };

        // TIM2 ticks at pclk1_timer / (PSC + 1).
        let divider =
            clock::timer_divider(self.frequencies.pclk1_timer as u64, TIMER_FREQ_HZ, 1 << 16);
        tim2.psc().write(|w| w.psc().set((divider - 1) as u16));
        tim2.arr().write(|w| w.arr().set(0xFFFF));
        // Loads the prescaler. TIM3 counts no trigger before its slave
        // mode is set.
        tim2.egr().write(|w| w.ug().set_bit());

        tim2.cr2().modify(|_r, w| w.mms().update());
        tim2.dier().write(|w| w.cc1ie().set_bit());

        tim3.smcr().write(|w| w.sms().ext_clock_mode().ts().itr1());
        tim3.cr2().modify(|_r, w| w.mms().update());
        tim4.smcr().write(|w| w.sms().ext_clock_mode().ts().itr2());

        tim4.cr1().modify(|_r, w| w.cen().set_bit());
        tim3.cr1().modify(|_r, w| w.cen().set_bit());
        tim2.cr1().modify(|_r, w| w.cen().set_bit());
    }
}

impl HardwareAbstractionLayer for STM32F1 {
    const NAME: &'static str = "STM32F1";
}

impl STM32F1 {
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
        rcc.apb1enr().modify(|_, w| {
            w.tim2en().set_bit();
            w.tim3en().set_bit();
            w.tim4en().set_bit()
        });

        nvic::enable(pac::Interrupt::TIM2 as u16);

        init_pendsv_priority(&mut SCB);

        let mut hal = STM32F1 { frequencies };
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

impl InterruptController for STM32F1 {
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

scars_khal::critical_section_impl!(STM32F1);
scars_khal::idle_thread_hooks!(STM32F1; 0);

// STM32F103xx interrupt count fits under 60. Size the table at 64 to
// cover the family with a small safety margin.
const MAX_INTERRUPT_NUMBER: usize = 64;

/// Read the 48-bit monotonic tick: TIM4, TIM3, TIM2, then TIM3 and TIM4
/// again, repeated on a change of TIM3 or TIM4; unchanged, they place
/// each count in the window of the timer above it. Correct for any
/// length of interrupt masking.
#[inline]
fn read_ticks() -> u64 {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    let tim3 = unsafe { &*pac::TIM3::ptr() };
    let tim4 = unsafe { &*pac::TIM4::ptr() };
    loop {
        let high = tim4.cnt().read().cnt().bits();
        let mid = tim3.cnt().read().cnt().bits();
        let low = tim2.cnt().read().cnt().bits();
        if tim3.cnt().read().cnt().bits() == mid && tim4.cnt().read().cnt().bits() == high {
            return ((high as u64) << 32) | ((mid as u64) << 16) | low as u64;
        }
    }
}

impl AlarmClockController for STM32F1 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;
    /// The priority `init` gives TIM2, the alarm's line.
    const ALARM_PRIORITY: u8 = 0;

    #[inline(always)]
    fn clock_ticks() -> u64 {
        read_ticks()
    }

    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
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
                // TIM2 matches the target's low 16 bits once in each of
                // its windows; the TIM2 interrupt returns for a match
                // ahead of the target.
                tim2.ccr1().write(|w| w.ccr().set(target as u16));
                // Drop any stale CC1IF latch from a match that fired
                // while CC1IE was masked, so re-enabling below does not
                // immediately dispatch a non-current wakeup.
                tim2.sr().modify(|_, w| w.cc1if().clear_bit());
                tim2.dier().modify(|_, w| w.cc1ie().set_bit());
                // If we missed the boat (now already past target), pend
                // CC1 manually so the kernel timer fires immediately.
                if read_ticks() >= target {
                    tim2.egr().write(|w| w.cc1g().set_bit());
                }
            }
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }
}

// F1 uses the active-idle hook instead of the default `wfi` so that
// probe-rs's SWD-driven RTT polling can observe kernel-timer output
// between thread ticks. See `scars_arch_cortex_m::on_idle_active`.
impl_core_controller!(STM32F1, on_idle = scars_arch_cortex_m::on_idle_active());

unsafe impl Sync for STM32F1 {}

unsafe extern "Rust" {
    /// Kernel callback fired when the monotonic clock reaches the
    /// last `set_wakeup` target. Re-armed on each call.
    fn _kernel_wakeup_handler();
}

/// Rust half of the TIM2 IRQ. A CC1 match runs the kernel alarm once the
/// 48-bit clock has reached `WAKEUP_TARGET`; a match in an earlier TIM2
/// window returns.
///
/// The naked-ASM wrapper below loads `CURRENT_THREAD_CONTEXT` before
/// and after this returns and tail-jumps to `_switch_context`, so any
/// thread the wakeup made runnable can take over immediately.
#[unsafe(no_mangle)]
extern "C" fn _scars_stm32f1_tim2_irq() {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    let sr = tim2.sr().read();

    if sr.cc1if().bit_is_set() {
        tim2.sr().modify(|_, w| w.cc1if().clear_bit());
        // A match in a TIM2 window ahead of the target's returns.
        let now = read_ticks();
        let target = WAKEUP_TARGET.load(Ordering::Acquire);
        if now >= target {
            WAKEUP_TARGET.store(u64::MAX, Ordering::Release);
            unsafe { _kernel_wakeup_handler() };
        }
    }
}

/// TIM2 IRQ entry — matches the F4 KHAL's pattern. Loads the
/// outgoing thread context, dispatches to the Rust handler, then
/// reads the incoming context and tail-jumps into `_switch_context`
/// so any newly-ready higher-priority thread runs without bouncing
/// through PendSV.
#[unsafe(naked)]
#[unsafe(export_name = "TIM2")]
#[unsafe(link_section = ".TIM2.user")]
pub unsafe extern "C" fn tim2() {
    core::arch::naked_asm!(
        // Inline the slot load instead of bl-ing into the macro-
        // generated getter. The slot is the `CURRENT_THREAD_CONTEXT`
        // static emitted by `impl_core_controller!` in this crate;
        // `sym` resolves it to its linker name. r4 caches the old
        // Context pointer across the handler (callee-saved by AAPCS);
        // r5/r6 pad the push to a 4-register / 16-byte aligned shape.
        "push   {{r4, r5, r6, lr}}",
        "ldr    r4, ={slot}",
        "ldr    r4, [r4]",
        "bl     _scars_stm32f1_tim2_irq",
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
        STM32F1::init();
        STM32F1::start_kernel();
    }
}

pub type HAL = STM32F1;
