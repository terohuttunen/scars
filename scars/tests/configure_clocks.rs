//! A `#[scars::configure_clocks]` function replaces the khal's clock
//! bring-up, and the kernel timer runs at `TIMER_FREQ_HZ` on the clock
//! tree it reports. Each board's hook brings up a tree other than the
//! khal's default and runs the core at `board::CORE_HZ`, a frequency
//! other than the default tree's on every chip but the nRF52840, whose
//! core runs at 64 MHz on either HFCLK source. `init` fails unless the
//! hook ran, and counts the core's cycles across 10 ms of the kernel
//! clock and fails unless the count is within 1% of `CORE_HZ` × 10 ms: a
//! hook that did not run leaves the core at the default frequency, and a
//! timer divider that ignored the reported clock stretches or shrinks the
//! 10 ms.
#![no_std]
#![no_main]

use scars::sync::atomic::{AtomicBool, Ordering};
use scars::time::{Duration, Instant};

/// Set by the hook; read by `init`.
static HOOK_RAN: AtomicBool = AtomicBool::new(false);

const WINDOW: Duration = Duration::from_millis(10);

/// The DWT cycle counter of the Cortex-M3 and up.
#[cfg(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-rp2350",
    feature = "khal-nrf52840"
))]
mod dwt {
    use core::ptr::{read_volatile, write_volatile};

    /// The counter's width.
    pub const MASK: u32 = u32::MAX;

    /// Start the counter: `DEMCR.TRCENA` and `DWT_CTRL.CYCCNTENA`.
    pub fn start() {
        const DEMCR: *mut u32 = 0xE000_EDFC as *mut u32;
        const DWT_CTRL: *mut u32 = 0xE000_1000 as *mut u32;
        // SAFETY: the architecture's fixed debug register addresses;
        // setting the enable bits has no other effect.
        unsafe {
            write_volatile(DEMCR, read_volatile(DEMCR) | 1 << 24);
            write_volatile(DWT_CTRL, read_volatile(DWT_CTRL) | 1);
        }
    }

    /// The core cycles counted since `start`, modulo `MASK + 1`.
    pub fn cycles() -> u32 {
        // SAFETY: as for `start`; a read has no side effect.
        unsafe { read_volatile(0xE000_1004 as *const u32) }
    }
}

/// 8 MHz HSE / PLLM 8 × PLLN 240 / PLLP 2 → 120 MHz SYSCLK; the khal's
/// default runs 180 MHz. AHB /1, APB1 /4 (30 MHz, timers 60 MHz), APB2
/// /2. Voltage scale 1 without over-drive and 3 flash wait states cover
/// 120 MHz.
#[cfg(feature = "khal-stm32f4")]
mod board {
    pub use super::dwt::{MASK, cycles, start};
    use scars::khal::ClockFrequencies;
    use scars::pac;
    use scars::sync::atomic::Ordering;

    pub const CORE_HZ: u64 = 120_000_000;

    #[scars::configure_clocks]
    fn clocks() -> ClockFrequencies {
        // SAFETY: the khal's `init` runs the hook alone, before the kernel
        // and the application, so nothing else reaches RCC, PWR or FLASH.
        let (rcc, pwr, flash) =
            unsafe { (&*pac::RCC::ptr(), &*pac::PWR::ptr(), &*pac::FLASH::ptr()) };

        rcc.apb1enr().modify(|_, w| w.pwren().set_bit());
        pwr.cr().modify(|_, w| unsafe { w.vos().bits(0b11) });

        rcc.cr().modify(|_, w| w.hseon().set_bit());
        while rcc.cr().read().hserdy().bit_is_clear() {}

        rcc.pllcfgr().write(|w| unsafe {
            w.pllm().bits(8);
            w.plln().bits(240);
            w.pllp().bits(0b00);
            w.pllq().bits(5);
            w.pllsrc().hse()
        });
        rcc.cr().modify(|_, w| w.pllon().set_bit());
        while rcc.cr().read().pllrdy().bit_is_clear() {}

        flash.acr().modify(|_, w| unsafe {
            w.latency().bits(3);
            w.prften().set_bit();
            w.icen().set_bit();
            w.dcen().set_bit()
        });

        rcc.cfgr().modify(|_, w| unsafe {
            w.hpre().bits(0b0000);
            w.ppre1().bits(0b101);
            w.ppre2().bits(0b100);
            w.sw().bits(0b10)
        });
        while rcc.cfgr().read().sws().bits() != 0b10 {}

        super::HOOK_RAN.store(true, Ordering::Relaxed);
        ClockFrequencies {
            sysclk: 120_000_000,
            hclk: 120_000_000,
            pclk1: 30_000_000,
            pclk1_timer: 60_000_000,
        }
    }
}

/// PLL1 on HSI / 4 × 50 / DIVP 4 → 200 MHz SYSCLK and core; the khal's
/// default runs 400 MHz. AXI and AHB /2 (100 MHz), APB /2 (50 MHz, APB1
/// timers 100 MHz). Voltage scale 1 on the LDO supply and 2 flash wait
/// states cover a 100 MHz AXI clock. The hook starts from the khal's
/// `reset_clocks` state: SYSCLK on HSI, every prescaler /1, PLLs off.
#[cfg(feature = "khal-stm32h7")]
mod board {
    pub use super::dwt::{MASK, cycles, start};
    use scars::khal::ClockFrequencies;
    use scars::pac;
    use scars::sync::atomic::Ordering;

    pub const CORE_HZ: u64 = 200_000_000;

    #[scars::configure_clocks]
    fn clocks() -> ClockFrequencies {
        // SAFETY: as in the STM32F4 hook.
        let (rcc, pwr, flash) =
            unsafe { (&*pac::RCC::ptr(), &*pac::PWR::ptr(), &*pac::FLASH::ptr()) };

        if pwr.cr3().read().scuen().bit_is_set() {
            pwr.cr3()
                .modify(|_, w| w.scuen().clear_bit().ldoen().set_bit().bypass().clear_bit());
        }
        while pwr.csr1().read().actvosrdy().bit_is_clear() {}
        pwr.d3cr().modify(|_, w| unsafe { w.vos().bits(0b11) });
        while pwr.d3cr().read().vosrdy().bit_is_clear() {}

        flash
            .acr()
            .write(|w| unsafe { w.latency().bits(2).wrhighfreq().bits(0b10) });
        while flash.acr().read().latency().bits() != 2 {}

        while rcc.cr().read().pll1rdy().is_ready() {}
        rcc.pllckselr()
            .modify(|_, w| w.pllsrc().hsi().divm1().set(4));
        rcc.pllcfgr().modify(|_, w| {
            w.pll1rge().range8();
            w.pll1vcosel().wide_vco();
            w.pll1fracen().clear_bit();
            w.divp1en().enabled();
            w.divq1en().disabled();
            w.divr1en().disabled()
        });
        rcc.pll1divr().write(|w| {
            unsafe { w.divn1().bits(50 - 1) };
            w.divp1().div4().divq1().set(1).divr1().set(1)
        });
        rcc.cr().modify(|_, w| w.pll1on().on());
        while rcc.cr().read().pll1rdy().is_not_ready() {}

        rcc.d1cfgr()
            .write(|w| w.d1cpre().div1().hpre().div2().d1ppre().div2());
        rcc.d2cfgr().write(|w| w.d2ppre1().div2().d2ppre2().div2());
        rcc.d3cfgr().write(|w| w.d3ppre().div2());
        rcc.cfgr()
            .modify(|_, w| w.timpre().default_x2().sw().pll1());
        while !rcc.cfgr().read().sws().is_pll1() {}

        super::HOOK_RAN.store(true, Ordering::Relaxed);
        ClockFrequencies {
            sysclk: 200_000_000,
            hclk: 100_000_000,
            pclk1: 50_000_000,
            pclk1_timer: 100_000_000,
        }
    }
}

/// HSI / 2 × PLLMUL 12 → 48 MHz SYSCLK; the khal's default stays on the
/// 8 MHz HSI. AHB and APB /1, so the APB timers run at 48 MHz, with 1
/// flash wait state. The core has no DWT cycle counter: SysTick counts
/// the core clock down from its 24-bit reload, its interrupt off.
#[cfg(feature = "khal-stm32f0")]
mod board {
    use core::ptr::{read_volatile, write_volatile};
    use scars::khal::ClockFrequencies;
    use scars::pac;
    use scars::sync::atomic::Ordering;

    pub const CORE_HZ: u64 = 48_000_000;

    #[scars::configure_clocks]
    fn clocks() -> ClockFrequencies {
        // SAFETY: as in the STM32F4 hook.
        let (rcc, flash) = unsafe { (&*pac::RCC::ptr(), &*pac::FLASH::ptr()) };

        flash
            .acr()
            .modify(|_, w| unsafe { w.latency().bits(1) }.prftbe().set_bit());

        rcc.cfgr().modify(|_, w| unsafe {
            w.pllsrc().bits(0);
            w.pllmul().bits(0b1010);
            w.hpre().bits(0b0000);
            w.ppre().bits(0b000)
        });
        rcc.cr().modify(|_, w| w.pllon().set_bit());
        while rcc.cr().read().pllrdy().bit_is_clear() {}

        rcc.cfgr().modify(|_, w| unsafe { w.sw().bits(0b10) });
        while rcc.cfgr().read().sws().bits() != 0b10 {}

        super::HOOK_RAN.store(true, Ordering::Relaxed);
        ClockFrequencies {
            sysclk: 48_000_000,
            hclk: 48_000_000,
            pclk: 48_000_000,
            pclk_timer: 48_000_000,
        }
    }

    /// SysTick's 24-bit count.
    pub const MASK: u32 = 0x00FF_FFFF;

    const SYST_CSR: *mut u32 = 0xE000_E010 as *mut u32;
    const SYST_RVR: *mut u32 = 0xE000_E014 as *mut u32;
    const SYST_CVR: *mut u32 = 0xE000_E018 as *mut u32;

    /// Run SysTick from the core clock, from its full reload, with its
    /// interrupt off.
    pub fn start() {
        // SAFETY: SysTick's fixed register addresses; nothing else uses
        // SysTick on this khal, and `TICKINT` stays clear.
        unsafe {
            write_volatile(SYST_RVR, MASK);
            write_volatile(SYST_CVR, 0);
            write_volatile(SYST_CSR, 0b101);
        }
    }

    /// The core cycles counted since `start`, modulo `MASK + 1`.
    pub fn cycles() -> u32 {
        // SAFETY: as for `start`; a read has no side effect.
        MASK - unsafe { read_volatile(SYST_CVR) }
    }
}

/// clk_ref on the 12 MHz XOSC divided by 2, 6 MHz, and clk_sys on
/// clk_ref; the khal's default leaves clk_ref at 12 MHz and clk_sys on
/// ROSC. The TICKS divider takes the 6 MHz clk_ref to `TIMER_FREQ_HZ`.
#[cfg(feature = "khal-rp2350")]
mod board {
    pub use super::dwt::{MASK, cycles, start};
    use scars::khal::ClockFrequencies;
    use scars::pac;
    use scars::sync::atomic::Ordering;

    pub const CORE_HZ: u64 = 6_000_000;

    #[scars::configure_clocks]
    fn clocks() -> ClockFrequencies {
        // SAFETY: the khal's `init` runs the hook alone, before the
        // kernel, the application and core 1, so nothing else reaches
        // CLOCKS.
        let clocks = unsafe { &*pac::CLOCKS::ptr() };

        clocks.clk_ref_div().write(|w| unsafe { w.int().bits(2) });
        clocks.clk_ref_ctrl().modify(|_, w| w.src().xosc_clksrc());
        while clocks.clk_ref_selected().read().bits() != 1 << 2 {}

        clocks.clk_sys_ctrl().modify(|_, w| w.src().clk_ref());
        while clocks.clk_sys_selected().read().bits() != 1 {}

        super::HOOK_RAN.store(true, Ordering::Relaxed);
        ClockFrequencies { clk_ref: 6_000_000 }
    }
}

/// HFCLK left on HFINT, the internal oscillator; the khal's default runs
/// it on the 32 MHz crystal. The core runs at 64 MHz and PCLK16M at
/// 16 MHz on either source, both from HFCLK.
#[cfg(feature = "khal-nrf52840")]
mod board {
    pub use super::dwt::{MASK, cycles, start};
    use scars::khal::ClockFrequencies;
    use scars::sync::atomic::Ordering;

    pub const CORE_HZ: u64 = 64_000_000;

    #[scars::configure_clocks]
    fn clocks() -> ClockFrequencies {
        super::HOOK_RAN.store(true, Ordering::Relaxed);
        ClockFrequencies {
            pclk16m: 16_000_000,
        }
    }
}

#[scars::init]
fn init() {
    if !HOOK_RAN.load(Ordering::Relaxed) {
        scars_test::test_fail()
    }

    board::start();
    let deadline = Instant::now() + WINDOW;
    let first = board::cycles();
    while Instant::now() < deadline {}
    let counted = (board::cycles().wrapping_sub(first) & board::MASK) as u64;

    let expected = board::CORE_HZ * WINDOW.as_micros() / 1_000_000;
    scars::println!(
        "{} cycles in {} us, {} expected",
        counted,
        WINDOW.as_micros(),
        expected
    );
    if counted.abs_diff(expected) > expected / 100 {
        scars_test::test_fail()
    }
    scars_test::test_succeed()
}
