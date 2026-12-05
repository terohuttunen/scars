#![no_std]
#![feature(linkage)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m_rt::entry;
pub use defmt::println;
use defmt_rtt as _;
use scars_arch_cortex_m::{impl_core_controller, init_pendsv_priority, nvic};
use scars_khal::*;

pub use stm32f4::*;

#[cfg(feature = "stm32f429")]
pub use stm32f4::stm32f429 as pac;
#[cfg(feature = "stm32f446")]
pub use stm32f4::stm32f446 as pac;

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
    /// APB1 timer clock = pclk1 × 2 when APB1 prescaler != 1, else pclk1.
    pub pclk1_timer: u32,
}

pub struct STM32F4 {
    frequencies: ClockFrequencies,
}

impl STM32F4 {
    /// Set up TIM2 + TIM5 chained as a 64-bit monotonic clock at
    /// `TIMER_FREQ_HZ` Hz. Both timers are 32-bit on STM32F4. Raises
    /// `ClockError::TimerClock` when the APB1 timer clock does not divide
    /// to `TIMER_FREQ_HZ` through TIM2's 16-bit prescaler.
    fn setup_clock(&mut self) {
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim5 = unsafe { &*pac::TIM5::ptr() };

        // TIM2 ticks at pclk1_timer / (PSC + 1).
        let divider =
            clock::timer_divider(self.frequencies.pclk1_timer as u64, TIMER_FREQ_HZ, 1 << 16);
        tim2.psc().write(|w| w.psc().set((divider - 1) as u16));

        // Auto-reload is 0xffff_ffff by default.
        tim2.egr().write(|w| w.ug().set_bit());

        // Set TIM2 master mode to Update.
        tim2.cr2().modify(|_r, w| w.mms().update());

        tim2.smcr().modify(|_, w| w.ts().itr0());

        // Trigger interrupt when cnt > compare.
        tim2.ccmr1_output().write(|w| w.oc1m().active_on_match());

        tim2.dier().write(|w| w.cc1ie().enabled());

        // TIM5 uses TIM2 as prescaler.
        tim5.psc().write(|w| w.psc().set(0));

        // Set TIM5 slave mode to external clock mode 1 (count on trigger).
        tim5.smcr().modify(|_r, w| w.sms().ext_clock_mode());

        // Start timers by setting CEN = 1.
        tim5.cr1().modify(|_r, w| w.cen().enabled());
        tim2.cr1().modify(|_r, w| w.cen().enabled());
    }
}

/// Bring up the clock tree and report its frequencies. `init` calls it
/// first, before the kernel starts: no kernel API is available. The
/// default runs `configure_default_clocks`; an application replaces it
/// for its board with a `#[scars::configure_clocks]` function, which
/// exports this symbol.
#[linkage = "weak"]
#[unsafe(no_mangle)]
pub fn _scars_configure_clocks() -> ClockFrequencies {
    configure_default_clocks()
}

/// The clock tree of an 8 MHz HSE crystal: PLL ×360/8/2 → 180 MHz
/// SYSCLK, AHB /1, APB1 /4 (45 MHz, timers 90 MHz), APB2 /2, voltage
/// scale 1 with over-drive, 5 flash wait states and the ART accelerator
/// on. Waits for HSE ready without bound.
pub fn configure_default_clocks() -> ClockFrequencies {
    let rcc = unsafe { &*pac::RCC::ptr() };
    let pwr = unsafe { &*pac::PWR::ptr() };
    let flash = unsafe { &*pac::FLASH::ptr() };

    // Enable PWR clock so we can write VOS / over-drive bits.
    rcc.apb1enr().modify(|_, w| w.pwren().set_bit());

    // VOS = Scale 1 (0b11) — required for sysclk above 144 MHz.
    pwr.cr().modify(|_, w| unsafe { w.vos().bits(0b11) });

    // Enable HSE and wait for ready.
    rcc.cr().modify(|_, w| w.hseon().set_bit());
    while rcc.cr().read().hserdy().bit_is_clear() {}

    // Configure PLL: HSE 8 MHz / PLLM=8 → 1 MHz VCO input;
    // ×PLLN=360 → 360 MHz VCO; /PLLP=2 → 180 MHz sysclk.
    rcc.pllcfgr().write(|w| unsafe {
        w.pllm().bits(8);
        w.plln().bits(360);
        w.pllp().bits(0b00); // /2
        w.pllq().bits(7);
        w.pllsrc().hse()
    });

    // Enable PLL and wait for ready.
    rcc.cr().modify(|_, w| w.pllon().set_bit());
    while rcc.cr().read().pllrdy().bit_is_clear() {}

    // Switch on the over-drive regulator (required above 168 MHz at
    // VOS scale 1) and wait for the regulator and switch to settle.
    pwr.cr().modify(|_, w| w.oden().set_bit());
    while pwr.csr().read().odrdy().bit_is_clear() {}
    pwr.cr().modify(|_, w| w.odswen().set_bit());
    while pwr.csr().read().odswrdy().bit_is_clear() {}

    // FLASH latency: 5 wait states for sysclk ≤ 180 MHz at VOS scale 1.
    // The ART accelerator's prefetch and its instruction and data caches,
    // which hold flash contents alone, hide the wait states.
    flash.acr().modify(|_, w| unsafe {
        w.latency().bits(5);
        w.prften().set_bit();
        w.icen().set_bit();
        w.dcen().set_bit()
    });

    // Bus prescalers and switch SYSCLK to PLL.
    rcc.cfgr().modify(|_, w| unsafe {
        w.hpre().bits(0b0000); // /1
        w.ppre1().bits(0b101); // /4 — APB1 = 45 MHz, APB1 timer = 90 MHz
        w.ppre2().bits(0b100); // /2 — APB2 = 90 MHz
        w.sw().bits(0b10) // PLL
    });
    while rcc.cfgr().read().sws().bits() != 0b10 {}

    ClockFrequencies {
        sysclk: 180_000_000,
        hclk: 180_000_000,
        pclk1: 45_000_000,
        pclk1_timer: 90_000_000,
    }
}

impl HardwareAbstractionLayer for STM32F4 {
    const NAME: &'static str = "STM32F4";
}

impl STM32F4 {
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
        // Enable TIM2 and TIM5 on APB1.
        rcc.apb1enr()
            .modify(|_, w| w.tim2en().set_bit().tim5en().set_bit());

        // Clock DMA1, an AHB master, in run mode; `RCC_AHB1LPENR.DMA1LPEN`,
        // set at reset, keeps it clocked in Sleep. While the core sleeps
        // with no AHB master clocked, debug port reads through the bus
        // matrix above 0x2000_4000 return the bus's previous data word
        // (ES0206 2.2.3 workaround).
        rcc.ahb1enr().modify(|_, w| w.dma1en().set_bit());

        // Make TIM2 IRQ deliverable. (Priority set below.)
        nvic::enable(pac::Interrupt::TIM2 as u16);

        init_pendsv_priority(&mut SCB);

        let mut hal = STM32F4 { frequencies };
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
/// the default 10 MHz.
pub const TIMER_FREQ_HZ: u64 = match option_env!("SCARS_TIMER_FREQ_HZ") {
    Some(hz) => clock::parse_timer_freq_hz(hz),
    None => 10_000_000,
};

pub struct InterruptClaim {
    interrupt_number: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number as u16
    }
}

impl InterruptController for STM32F4 {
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

scars_khal::critical_section_impl!(STM32F4);
scars_khal::idle_thread_hooks!(STM32F4; 0);

// Upper bound on the IRQ number for kernel data-structure sizing.
// Both stm32f429 (DMA2D = 90) and stm32f446 (FMPI2C1_ERR = 96) fit
// under 97. Keep one number that covers every chip the crate selects;
// over-sizing slightly costs a few entries in the kernel's interrupt
// table.
const MAX_INTERRUPT_NUMBER: usize = 97;

impl AlarmClockController for STM32F4 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;
    /// The priority `init` gives TIM2, the alarm's line.
    const ALARM_PRIORITY: u8 = 0;

    /// Reads TIM5, TIM2 and TIM5 again, repeated on a TIM5 change; an
    /// unchanged TIM5 places TIM2's count in its window. Correct for any
    /// preemption between the reads and any length of interrupt masking.
    #[inline(always)]
    fn clock_ticks() -> u64 {
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim5 = unsafe { &*pac::TIM5::ptr() };
        loop {
            let high = tim5.cnt().read().bits();
            let low = tim2.cnt().read().bits();
            let new_high = tim5.cnt().read().bits();
            if new_high == high {
                return ((high as u64) << 32) + low as u64;
            }
            // There was an overflow in tim2, re-read
        }
    }

    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // Interrupts masked against the TIM2 interrupt's clear of its status
        // and read of TIM5 CCR1, outside the local lock's count: the section
        // releases every local lock it takes.
        let was_enabled = nvic::mask_interrupts();
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim5 = unsafe { &*pac::TIM5::ptr() };
        match at {
            None => {
                tim2.dier().modify(|_, w| w.cc1ie().disabled());
                tim2.sr().modify(|_, w| w.cc1if().clear_bit());
            }
            Some(target) => {
                let compare_high = (target >> 32) as u32;
                let compare_low = (target & 0xffff_ffff) as u32;

                tim2.ccr1().write(|w| w.set(compare_low));
                tim5.ccr1().write(|w| w.set(compare_high));
                // Drop any stale CC1IF latch from a match that fired
                // while CC1IE was masked, so re-enabling below does not
                // immediately dispatch a non-current wakeup.
                tim2.sr().modify(|_, w| w.cc1if().clear_bit());
                tim2.dier().modify(|_, w| w.cc1ie().enabled());

                // A target the clock has reached, its current tick
                // included, may have matched before the clear above:
                // pend the compare interrupt for it.
                if Self::clock_ticks() >= target {
                    tim2.egr().write(|w| w.cc1g().set_bit());
                }
            }
        }
        nvic::restore_interrupts(was_enabled);
    }
}

impl_core_controller!(STM32F4);

/// TIM2 IRQ — STM32F4's monotonic-clock alarm. Reads the chained
/// TIM2/TIM5 64-bit counter against the 64-bit compare and either
/// returns early (low-word fired but high word not yet at compare) or
/// enters `_kernel_wakeup_handler` to fire expired kernel timers.
///
/// The hard-coded addresses (0x40000010 = TIM2_SR, 0x40000C24 = TIM5_CNT,
/// 0x40000C34 = TIM5_CCR1) are part of the APB1 peripheral map and
/// identical across every STM32F4 part this crate supports.
#[unsafe(naked)]
#[unsafe(export_name = "TIM2")]
#[unsafe(link_section = ".TIM2.user")]
pub unsafe extern "C" fn tim2() {
    core::arch::naked_asm!(
        // Clear TIM2 interrupt bits in SR register
        "movw   r1, 0x0010",
        "movt   r1, 0x4000",
        "mov    r2, #0",
        "str    r2, [r1]",
        // Read TIM5 CNT register
        "movw   r1, 0x0C24",
        "movt   r1, 0x4000",
        "ldr    r2, [r1]",
        // Read TIM5 CCR1
        "movw   r1, 0x0C34",
        "movt   r1, 0x4000",
        "ldr    r3, [r1]",
        // If TIM5 CNT < TIM5 CCR1 (compare register), then the timer has
        // not yet reached the 64bit compare value, and this interrupt
        // from TIM2 can be ignored. Both words are unsigned, so the
        // comparison is too (`lo`). Fast-path return runs entirely
        // before any bl, so lr still holds EXC_RETURN.
        "cmp    r2, r3",
        "it     lo",
        "bxlo   lr",
        // Expired path. Inline the slot load to avoid the
        // function-call indirection of a getter `bl`. The slot is
        // `CURRENT_THREAD_CONTEXT` emitted in this crate by
        // `impl_core_controller!`. r4 caches the old Context*
        // (callee-saved) across the handler; r5/r6 pad the push to a
        // 4-register / 16-byte / 8-byte-aligned frame.
        "push   {{r4, r5, r6, lr}}",
        "ldr    r4, ={slot}",
        "ldr    r4, [r4]",
        "bl     _kernel_wakeup_handler",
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
        STM32F4::init();
        STM32F4::start_kernel();
    }
}

pub type HAL = STM32F4;
