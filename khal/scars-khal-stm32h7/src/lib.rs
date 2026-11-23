#![no_std]
#![feature(linkage)]

use core::arch::{asm, naked_asm};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m::peripheral::{NVIC, SCB, SYST};
use cortex_m::register::basepri;
use cortex_m_rt::entry;
pub use defmt::println;
use defmt_rtt as _;
use scars_arch_cortex_m::{impl_core_controller, init_pendsv_priority, nvic};
use scars_khal::*;

pub use stm32h7::*;

#[cfg(feature = "stm32h743v")]
pub use stm32h7::stm32h743v as pac;
#[cfg(feature = "stm32h753v")]
pub use stm32h7::stm32h753v as pac;

pub use pac::{Interrupt, Peripherals};

const PRIO_BITS: u8 = pac::NVIC_PRIO_BITS;

defmt::timestamp!("{=u32:us}", 0);

/// Ends the run with exit code 1.
#[defmt::panic_handler]
fn defmt_panic() -> ! {
    scars_arch_cortex_m::on_exit(1)
}

/// Runs from the reset handler before RAM initialization, on the stack
/// pointer the entry path arrived with. Selects the main stack pointer
/// for thread mode and clears the FP context flag: a resident bootloader
/// that ran its threads on the process stack jumps with CONTROL.SPSEL
/// set, which would leave the kernel's init on PSP and exceptions on MSP
/// sharing one stack top. Both pointers hold the vector table's stack
/// value at this point, so the switch loses nothing. Disables the MPU
/// ahead of the RAM initialization that follows, since a bootloader's
/// region map may exclude the RAM the image is linked into.
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __pre_init() {
    naked_asm!(
        "movs   r0, #0",
        "msr    control, r0",
        // MPU_CTRL
        "movw   r1, #0xed94",
        "movt   r1, #0xe000",
        "str    r0, [r1]",
        "dsb",
        "isb",
        "bx     lr",
    );
}

/// The frequencies of the clock tree `_scars_configure_clocks` brought
/// up. `setup_clock` derives the kernel timer's prescaler from
/// `pclk1_timer`.
#[derive(Copy, Clone, Debug)]
pub struct ClockFrequencies {
    pub sysclk: u32,
    pub hclk: u32,
    pub pclk1: u32,
    pub pclk1_timer: u32,
}

pub struct STM32H7 {
    frequencies: ClockFrequencies,
}

impl STM32H7 {
    /// Chains TIM2 (32-bit, `TIMER_FREQ_HZ`) into TIM3 (16-bit) as a
    /// 48-bit monotonic counter: TIM2 emits its update event on TRGO,
    /// which the H7 trigger map routes to TIM3's ITR1; TIM3 counts it
    /// in external clock mode 1. Neither of the 32-bit timers (TIM2,
    /// TIM5) has a trigger input from the other on the H7. The counter
    /// wraps after 2^48 ticks. Raises `ClockError::TimerClock` when the
    /// APB1 timer clock does not divide to `TIMER_FREQ_HZ` through TIM2's
    /// 16-bit prescaler.
    fn setup_clock(&mut self) {
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim3 = unsafe { &*pac::TIM3::ptr() };

        // TIM2 ticks at pclk1_timer / (PSC + 1).
        let divider =
            clock::timer_divider(self.frequencies.pclk1_timer as u64, TIMER_FREQ_HZ, 1 << 16);
        tim2.psc()
            .write(|w| unsafe { w.psc().bits((divider - 1) as u16) });
        tim2.egr().write(|w| w.ug().set_bit());

        tim2.cr2().modify(|_r, w| w.mms().update());
        tim2.ccmr1_output()
            .write(|w| unsafe { w.oc1m().bits(0b001) }); // active on match
        tim2.dier().write(|w| w.cc1ie().set_bit());

        tim3.psc().write(|w| unsafe { w.psc().bits(0) });
        tim3.smcr().write(|w| w.sms().ext_clock_mode().ts().itr1());
        tim3.cr1().modify(|_r, w| w.cen().set_bit());
        tim2.cr1().modify(|_r, w| w.cen().set_bit());
    }
}

/// Drives the core's exception state to its reset values: SysTick
/// stopped and unpended, every NVIC line disabled and unpended, the
/// system handlers at priority 0 with no priority grouping and the
/// configurable fault handlers disabled, the CCR trap enables clear,
/// BASEPRI at 0, PRIMASK and FAULTMASK clear. A resident bootloader
/// hands off with its own lines enabled or pending, SysTick counting,
/// its handler priorities in place and BASEPRI raised; a stray SysTick
/// or a pending line of a peripheral whose clock the bootloader gated
/// would otherwise dispatch into the kernel before any handler is
/// registered, and an SVCall left below a raised BASEPRI escalates to
/// HardFault.
fn reset_core_state(syst: &mut SYST, nvic: &mut NVIC, scb: &mut SCB) {
    const ICSR_PENDSTCLR: u32 = 1 << 25;
    const ICSR_PENDSVCLR: u32 = 1 << 27;
    const FPCCR_LSPACT: u32 = 1 << 0;
    const SCR_SLEEP_MODES: u32 = 0b1_0110;
    const AIRCR_VECTKEY: u32 = 0x05fa << 16;
    const SHCSR_FAULT_ENABLES: u32 = 0b111 << 16;
    const CCR_TRAPS: u32 = 0b11_1011;
    syst.disable_interrupt();
    syst.disable_counter();
    unsafe {
        scb.icsr.write(ICSR_PENDSTCLR | ICSR_PENDSVCLR);
        // SLEEPDEEP would turn the idle `wfi` into a Stop-mode entry
        // that halts the kernel timer's clock.
        scb.scr.modify(|r| r & !SCR_SLEEP_MODES);
        // A lazy FP save left active by the bootloader would land on
        // its stack at the first FP instruction.
        (*cortex_m::peripheral::FPU::PTR)
            .fpccr
            .modify(|r| r & !FPCCR_LSPACT);
    }
    for reg in 0..MAX_INTERRUPT_NUMBER.div_ceil(32) {
        unsafe {
            nvic.icer[reg].write(u32::MAX);
            nvic.icpr[reg].write(u32::MAX);
        }
    }
    for prio in scb.shpr.iter() {
        unsafe {
            prio.write(0);
        }
    }
    unsafe {
        scb.aircr.write(AIRCR_VECTKEY);
        scb.shcsr.modify(|r| r & !SHCSR_FAULT_ENABLES);
        scb.ccr.modify(|r| r & !CCR_TRAPS);
        basepri::write(0);
        asm!("cpsie f", "cpsie i", options(nomem, nostack));
    }
}

/// Drives the RCC from any configuration a bootloader hands off to the
/// state `_scars_configure_clocks` starts from: SYSCLK on the 64 MHz HSI
/// with every domain and bus prescaler at /1, PLL1-3 and HSE stopped, a
/// state valid at any voltage scale and flash latency, and the Sleep-mode
/// peripheral clock enables at their reset values.
fn reset_clocks() {
    let rcc = unsafe { &*pac::RCC::ptr() };

    rcc.cr().modify(|_, w| w.hsion().on().hsidiv().div1());
    while rcc.cr().read().hsirdy().is_not_ready() {}

    rcc.cfgr().modify(|_, w| w.sw().hsi());
    while !rcc.cfgr().read().sws().is_hsi() {}

    rcc.d1cfgr()
        .write(|w| w.d1cpre().div1().hpre().div1().d1ppre().div1());
    rcc.d2cfgr().write(|w| w.d2ppre1().div1().d2ppre2().div1());
    rcc.d3cfgr().write(|w| w.d3ppre().div1());

    rcc.cr()
        .modify(|_, w| w.pll1on().off().pll2on().off().pll3on().off().hseon().off());

    // A bootloader that gates its peripherals off clears their Sleep-mode
    // clock enables with the run-mode ones. At the reset values (RM0433;
    // the PAC's SVD declares 0 for these registers) an enabled peripheral
    // stays clocked through the idle `wfi`, which the kernel timer
    // requires.
    unsafe {
        rcc.ahb1lpenr().write(|w| w.bits(0x1e03_8023));
        rcc.ahb2lpenr().write(|w| w.bits(0xe000_0271));
        rcc.ahb3lpenr().write(|w| w.bits(0xf001_5131));
        rcc.ahb4lpenr().write(|w| w.bits(0x3128_07ff));
        rcc.apb1llpenr().write(|w| w.bits(0xe8ff_c3ff));
        rcc.apb1hlpenr().write(|w| w.bits(0x0000_0136));
        rcc.apb2lpenr().write(|w| w.bits(0x31d7_3033));
        rcc.apb3lpenr().write(|w| w.bits(0x0000_0048));
        rcc.apb4lpenr().write(|w| w.bits(0x0021_deaa));
    }
}

/// Bring up the clock tree and report its frequencies. `init` calls it
/// before the kernel starts, from the state `reset_clocks` leaves: no
/// kernel API is available. The default runs `configure_default_clocks`;
/// an application replaces it for its board with a
/// `#[scars::configure_clocks]` function, which exports this symbol.
#[linkage = "weak"]
#[unsafe(no_mangle)]
pub fn _scars_configure_clocks() -> ClockFrequencies {
    configure_default_clocks()
}

/// SYSCLK at 400 MHz from PLL1 on HSI (/4, x50, /2), at voltage scale 1
/// on the LDO supply, the highest frequency of both silicon revisions
/// there: the AXI and AHB buses at 200 MHz with 2 flash wait states, the
/// APB buses at 100 MHz, and the APB1 timers at 200 MHz.
pub fn configure_default_clocks() -> ClockFrequencies {
    let rcc = unsafe { &*pac::RCC::ptr() };
    let pwr = unsafe { &*pac::PWR::ptr() };
    // The supply configuration, the LDO, is written once after power-on;
    // a bootloader's write locked it. The voltage scale changes only
    // once the supply is ready.
    if pwr.cr3().read().scuen().bit_is_set() {
        pwr.cr3()
            .modify(|_, w| w.scuen().clear_bit().ldoen().set_bit().bypass().clear_bit());
    }
    while pwr.csr1().read().actvosrdy().bit_is_clear() {}
    // Voltage scale 1 (`VOS = 0b11`) ahead of the frequency it admits.
    pwr.d3cr().modify(|_, w| unsafe { w.vos().bits(0b11) });
    while pwr.d3cr().read().vosrdy().bit_is_clear() {}

    // The flash latency for a 200 MHz AXI clock at voltage scale 1
    // (RM0433, table 17), in force before the clock rises.
    let flash = unsafe { &*pac::FLASH::ptr() };
    flash
        .acr()
        .write(|w| unsafe { w.latency().bits(2).wrhighfreq().bits(0b10) });
    while flash.acr().read().latency().bits() != 2 {}

    // PLL1 takes its configuration while it is off: a 16 MHz reference
    // (HSI / 4), an 800 MHz VCO (x50) and the P output at /2.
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
        w.divp1().div2().divq1().set(1).divr1().set(1)
    });
    rcc.cr().modify(|_, w| w.pll1on().on());
    while rcc.cr().read().pll1rdy().is_not_ready() {}

    rcc.d1cfgr()
        .write(|w| w.d1cpre().div1().hpre().div2().d1ppre().div2());
    rcc.d2cfgr().write(|w| w.d2ppre1().div2().d2ppre2().div2());
    rcc.d3cfgr().write(|w| w.d3ppre().div2());

    // `TIMPRE` at its reset value clocks the APB1 timers at twice the
    // bus frequency for a bus prescaler above /1.
    rcc.cfgr()
        .modify(|_, w| w.timpre().default_x2().sw().pll1());
    while !rcc.cfgr().read().sws().is_pll1() {}

    ClockFrequencies {
        sysclk: 400_000_000,
        hclk: 200_000_000,
        pclk1: 100_000_000,
        pclk1_timer: 200_000_000,
    }
}

impl HardwareAbstractionLayer for STM32H7 {
    const NAME: &'static str = "STM32H7";
}

impl STM32H7 {
    /// Bring up the hardware the kernel takes and write the khal's
    /// instance.
    ///
    /// # Safety
    /// Called once, by the entry point of the default core, ahead of
    /// `start_kernel`.
    unsafe fn init() {
        let cortex_m::Peripherals {
            mut NVIC,
            mut SCB,
            mut SYST,
            mut CPUID,
            ..
        } = unsafe { cortex_m::Peripherals::steal() };

        reset_core_state(&mut SYST, &mut NVIC, &mut SCB);

        // The instruction and data caches, each invalidated as it is
        // enabled; one a bootloader enabled stays as it is. Code is
        // written only before the image starts, by the flash programmer
        // or by the debugger that loads a RAM image. The debugger's data
        // accesses look up the data cache (Cortex-M7 TRM 9.2), so the RTT
        // buffers and the semihosting parameters need no maintenance.
        SCB.enable_icache();
        SCB.enable_dcache(&mut CPUID);

        reset_clocks();
        let frequencies = _scars_configure_clocks();

        let rcc = unsafe { &*pac::RCC::ptr() };
        // APB1 LOW enable register — H7 splits APB1 into low/high.
        rcc.apb1lenr()
            .modify(|_, w| w.tim2en().set_bit().tim3en().set_bit());
        // A timer keeps its registers while clock-gated; the reset pulse
        // returns both to their reset state after a bootloader that ran
        // its own tick on one of them.
        rcc.apb1lrstr()
            .modify(|_, w| w.tim2rst().set_bit().tim3rst().set_bit());
        rcc.apb1lrstr()
            .modify(|_, w| w.tim2rst().clear_bit().tim3rst().clear_bit());

        nvic::enable(pac::Interrupt::TIM2 as u16);

        init_pendsv_priority(&mut SCB);

        let mut hal = STM32H7 { frequencies };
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

impl InterruptController for STM32H7 {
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

scars_khal::critical_section_impl!(STM32H7);
scars_khal::idle_thread_hooks!(STM32H7; 0);

// STM32H753 has up to ~166 interrupts; round up.
const MAX_INTERRUPT_NUMBER: usize = 168;

impl AlarmClockController for STM32H7 {
    const TICK_FREQ_HZ: u64 = TIMER_FREQ_HZ;
    /// The priority `init` gives TIM2, the alarm's line.
    const ALARM_PRIORITY: u8 = 0;

    #[inline(always)]
    fn clock_ticks() -> u64 {
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim3 = unsafe { &*pac::TIM3::ptr() };
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        loop {
            let high = tim3.cnt().read().bits();
            let low = tim2.cnt().read().bits();
            let new_high = tim3.cnt().read().bits();
            if new_high == high {
                // SAFETY: pairs with the acquisition above.
                unsafe { Self::release_local_lock() };
                return ((high as u64) << 32) + low as u64;
            }
        }
    }

    #[inline(always)]
    fn set_wakeup(at: Option<u64>) {
        // SAFETY: paired with the release below, on this core.
        unsafe { Self::acquire_local_lock() };
        let tim2 = unsafe { &*pac::TIM2::ptr() };
        let tim3 = unsafe { &*pac::TIM3::ptr() };
        match at {
            None => {
                tim2.dier().modify(|_, w| w.cc1ie().clear_bit());
                tim2.sr().modify(|_, w| w.cc1if().clear_bit());
            }
            Some(target) => {
                // Bits 48 and up have no counter: a target past the
                // counter's last tick waits for that tick, after every
                // target the counter reaches.
                let target = target.min((1 << 48) - 1);
                let compare_high = ((target >> 32) & 0xffff) as u32;
                let compare_low = (target & 0xffff_ffff) as u32;

                tim2.ccr1().write(|w| unsafe { w.bits(compare_low) });
                tim3.ccr1().write(|w| unsafe { w.bits(compare_high) });
                // Drop any stale CC1IF latch from a match that fired
                // while CC1IE was masked, so re-enabling below does not
                // immediately dispatch a non-current wakeup.
                tim2.sr().modify(|_, w| w.cc1if().clear_bit());
                tim2.dier().modify(|_, w| w.cc1ie().set_bit());

                // A target the clock has reached, its current tick
                // included, may have matched before the clear above:
                // pend the compare interrupt for it.
                if Self::clock_ticks() >= target {
                    tim2.egr().write(|w| w.cc1g().set_bit());
                }
            }
        }
        // SAFETY: pairs with the acquisition above.
        unsafe { Self::release_local_lock() };
    }
}

impl_core_controller!(STM32H7);

unsafe impl Sync for STM32H7 {}

/// TIM2 IRQ — see scars-khal-stm32f4 for the algorithm, with TIM3 as
/// the high word. The hard-coded addresses (TIM2 SR @ 0x40000010, TIM3
/// CNT @ 0x40000424, TIM3 CCR1 @ 0x40000434) live in the APB1 peripheral
/// window which is mapped at the same base on every Cortex-M STM32
/// family this crate handles.
#[unsafe(naked)]
#[unsafe(export_name = "TIM2")]
#[unsafe(link_section = ".TIM2.user")]
pub unsafe extern "C" fn tim2() {
    core::arch::naked_asm!(
        "movw   r1, 0x0010",
        "movt   r1, 0x4000",
        "mov    r2, #0",
        "str    r2, [r1]",
        "movw   r1, 0x0424",
        "movt   r1, 0x4000",
        "ldr    r2, [r1]",
        "movw   r1, 0x0434",
        "movt   r1, 0x4000",
        "ldr    r3, [r1]",
        // TIM3 CNT below TIM3 CCR1, compared unsigned (`lo`): the clock
        // has not reached the compare. Fast-path return runs before any
        // bl, so lr still holds EXC_RETURN.
        "cmp    r2, r3",
        "it     lo",
        "bxlo   lr",
        // Expired path. Inline the slot load via `sym` resolution to
        // the macro-emitted CURRENT_THREAD_CONTEXT. r4 caches
        // old Context* across the handler (callee-saved); r5/r6 pad
        // the push to a 4-register / 16-byte / 8-byte-aligned frame.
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
        STM32H7::init();
        STM32H7::start_kernel();
    }
}

pub type HAL = STM32H7;
