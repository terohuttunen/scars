//! NVIC-based [`InterruptController`] implementation for RP2350.
//!
//! Delegates to [`scars_arch_cortex_m::nvic`] for the actual register
//! access. The only RP2350-specific bit is the priority-bits count
//! (4 bits → 16 levels) and the size of the per-IRQ kernel table
//! ([`MAX_INTERRUPT_NUMBER`]).

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars_arch_cortex_m::nvic;
use scars_khal::{CoreController, GetInterruptNumber, InterruptController};

use crate::{PRIO_BITS, RP2350, pac, sio_cpuid};

pub struct InterruptClaim {
    interrupt_number: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number as u16
    }
}

impl InterruptController for RP2350 {
    const MAX_INTERRUPT_PRIORITY: usize = nvic::Nvic::<PRIO_BITS>::MAX_INTERRUPT_PRIORITY as usize;
    const MAX_INTERRUPT_NUMBER: usize = MAX_INTERRUPT_NUMBER;
    /// The kernel alarm's line of each core and the cross-core doorbell.
    const KERNEL_INTERRUPTS: &'static [u16] = &[
        pac::Interrupt::TIMER0_IRQ_0 as u16,
        pac::Interrupt::TIMER0_IRQ_1 as u16,
        pac::Interrupt::SIO_IRQ_BELL as u16,
    ];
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
        let core = sio_cpuid() as usize;
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe { nvic::acquire_local_lock(&LOCAL_LOCK_DEPTH[core], &LOCAL_LOCK_SAVED[core]) }
    }

    #[inline(always)]
    unsafe fn release_local_lock() {
        let core = sio_cpuid() as usize;
        // SAFETY: the caller's pairing contract, over this core's count.
        unsafe { nvic::release_local_lock(&LOCAL_LOCK_DEPTH[core], &LOCAL_LOCK_SAVED[core]) }
    }

    #[inline(always)]
    fn local_lock_depth() -> u32 {
        // Relaxed: written by this core alone.
        LOCAL_LOCK_DEPTH[sio_cpuid() as usize].load(Ordering::Relaxed)
    }
}

/// Mask nesting of each core, indexed by `SIO.CPUID`, counted by
/// `acquire_local_lock` and `release_local_lock` on that core.
static LOCAL_LOCK_DEPTH: [AtomicU32; <RP2350 as CoreController>::NUM_CORES] =
    [const { AtomicU32::new(0) }; <RP2350 as CoreController>::NUM_CORES];

/// Whether interrupts were enabled at each core's outermost
/// `acquire_local_lock`, indexed by `SIO.CPUID`.
static LOCAL_LOCK_SAVED: [AtomicBool; <RP2350 as CoreController>::NUM_CORES] =
    [const { AtomicBool::new(false) }; <RP2350 as CoreController>::NUM_CORES];

// RP2350 has 52 user IRQ lines (0..=51); round up to leave headroom in
// the kernel's per-IRQ table.
const MAX_INTERRUPT_NUMBER: usize = 64;
