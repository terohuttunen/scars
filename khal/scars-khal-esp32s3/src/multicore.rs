//! Core 1's launch, the cross-core doorbells, and core 1's exit through
//! core 0.
//!
//! Core 0's `Esp32S3::init` calls [`launch_core1`] once its own
//! interrupts are set up. It stores core 1's entry, `_start_core1`, as
//! the ROM's APP CPU boot address and releases core 1 from stall, clock
//! gating and reset; the ROM on core 1 jumps there. `init_core1` sets up
//! core 1's interrupts and enters `Esp32S3::start_kernel`, and core 1's
//! `start_first_thread` reports it alive, which `launch_core1` waits for:
//! from then on core 1's scheduler is published, and cross-core
//! operations targeting it are safe.
//!
//! Each core's doorbell is a `FROM_CPU_INTR` source routed to its kernel
//! line: `FROM_CPU_INTR2` rings core 0, `FROM_CPU_INTR3` core 1. A
//! doorbell stays asserted until its core's alarm trap clears it, so a
//! ring never waits, from any context, and the rings made before the
//! clear merge into one service call.
//!
//! The debugger services the semihosting of core 0 alone: core 1 hands
//! its exit to core 0 through core 0's doorbell, and parks.

use crate::{Esp32S3, pac};
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use scars_khal::{CoreController, KernelCallbacks};

/// The doorbell source of each core.
pub(crate) const DOORBELL_SOURCES: [u16; 2] = [
    pac::Interrupt::FROM_CPU_INTR2 as u16,
    pac::Interrupt::FROM_CPU_INTR3 as u16,
];

/// The `SYSTEM_CPU_INTR_FROM_CPU_n` register of each core's doorbell.
const DOORBELL_REGISTERS: [usize; 2] = [2, 3];

/// The ROM's `ets_set_appcpu_boot_addr` (the ROM's `esp32s3.rom.ld`):
/// stores the address the ROM's boot of the APP CPU jumps to, 0 to keep
/// it waiting.
const ETS_SET_APPCPU_BOOT_ADDR: usize = 0x4000_0720;

unsafe extern "C" {
    /// Core 1's entry point, in `start.S`.
    fn _start_core1();
}

/// Set by core 1's `start_first_thread`, once core 1's scheduler is
/// published, and read by [`launch_core1`] on core 0. Its `Release`
/// store pairs with the `Acquire` load, so core 0 reads the scheduler
/// as core 1 published it.
static CORE1_ALIVE: AtomicBool = AtomicBool::new(false);

/// Set by core 1's `exit_through_core0`, read by core 0's doorbell
/// dispatch and by `launch_core1`. Its `Release` store and the reads'
/// `Acquire` loads pair, so core 0 reads `EXIT_CODE` as stored.
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// The code core 1 exits with, stored before `EXIT_REQUESTED` is set.
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

fn doorbell(core: usize) -> &'static pac::system::CPU_INTR_FROM_CPU {
    // SAFETY: the kernel owns the doorbell registers.
    unsafe { &*pac::SYSTEM::PTR }.cpu_intr_from_cpu(DOORBELL_REGISTERS[core])
}

/// Ring the doorbell of `core`. Never blocks. The caller has published
/// whatever kernel state the receiver observes; the volatile store that
/// rings is ordered after it (`memw`).
pub(crate) fn ring(core: usize) {
    doorbell(core).write(|w| w.cpu_intr().set_bit());
}

/// Whether the doorbell of `core` is rung.
pub(crate) fn rung(core: usize) -> bool {
    doorbell(core).read().cpu_intr().bit_is_set()
}

/// Clear the doorbell of `core`. A ring after the clear asserts it
/// again; the state of a ring before it was published ahead of its
/// doorbell write, so the service call the clearing trap requests
/// observes it.
pub(crate) fn clear(core: usize) {
    doorbell(core).write(|w| w.cpu_intr().clear_bit());
}

/// Exit with the code core 1 handed over, when it did. From core 0's
/// doorbell dispatch.
pub(crate) fn exit_if_requested() {
    // `Acquire` pairs with `exit_through_core0`'s `Release` store.
    if EXIT_REQUESTED.load(Ordering::Acquire) {
        <Esp32S3 as CoreController>::on_exit(EXIT_CODE.load(Ordering::Relaxed))
    }
}

/// End the run with `exit_code` from core 1: publish it to core 0, ring
/// core 0's doorbell, and park with interrupts masked. Core 0's doorbell
/// dispatch exits with the code once its interrupts admit it.
pub(crate) fn exit_through_core0(exit_code: i32) -> ! {
    EXIT_CODE.store(exit_code, Ordering::Relaxed);
    EXIT_REQUESTED.store(true, Ordering::Release);
    ring(0);
    scars_arch_xtensa::park()
}

/// Report core 1 alive. From core 1's `start_first_thread`, after its
/// scheduler is published.
pub(crate) fn signal_core1_alive() {
    CORE1_ALIVE.store(true, Ordering::Release);
}

/// Start core 1 and wait until its scheduler is published. From core 0's
/// `init`, with core 0's doorbell routed. Exits with core 1's code when
/// core 1 exits before it is alive.
pub(crate) fn launch_core1() {
    let rtc_cntl = unsafe { &*pac::RTC_CNTL::PTR };
    let system = unsafe { &*pac::SYSTEM::PTR };
    // The software stall of the APP CPU, in two fields.
    rtc_cntl
        .sw_cpu_stall()
        .modify(|_, w| unsafe { w.sw_stall_appcpu_c1().bits(0) });
    rtc_cntl
        .options0()
        .modify(|_, w| unsafe { w.sw_stall_appcpu_c0().bits(0) });
    // SAFETY: the ROM function stores the boot address, which the ROM on
    // core 1 jumps to once released.
    unsafe {
        let set_boot_addr: unsafe extern "C" fn(u32) =
            core::mem::transmute(ETS_SET_APPCPU_BOOT_ADDR);
        set_boot_addr(_start_core1 as *const () as u32);
    }
    system
        .core_1_control_0()
        .modify(|_, w| w.control_core_1_clkgate_en().set_bit());
    system
        .core_1_control_0()
        .modify(|_, w| w.control_core_1_runstall().clear_bit());
    system
        .core_1_control_0()
        .modify(|_, w| w.control_core_1_reseting().set_bit());
    system
        .core_1_control_0()
        .modify(|_, w| w.control_core_1_reseting().clear_bit());
    // `Acquire`: pairs with `signal_core1_alive`'s `Release` store.
    while !CORE1_ALIVE.load(Ordering::Acquire) {
        exit_if_requested();
        core::hint::spin_loop();
    }
}

/// Core 1's Rust entry point, which `_start_core1` calls once the
/// windows, vectors and stack are set up. Clears the ROM's boot address,
/// so a reset of core 1 waits in the ROM, sets up core 1's interrupts,
/// and enters `Esp32S3::start_kernel`.
#[unsafe(no_mangle)]
extern "C" fn init_core1() -> ! {
    // SAFETY: as in `launch_core1`; 0 keeps a reset core 1 waiting.
    unsafe {
        let set_boot_addr: unsafe extern "C" fn(u32) =
            core::mem::transmute(ETS_SET_APPCPU_BOOT_ADDR);
        set_boot_addr(0);
    }
    // SAFETY: core 1's entry point runs once, after core 0 launched it;
    // core 0 waits in `launch_core1` meanwhile.
    unsafe {
        Esp32S3::init_core_interrupts(1);
        Esp32S3::start_kernel()
    }
}
