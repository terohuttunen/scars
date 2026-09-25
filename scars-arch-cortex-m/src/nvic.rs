//! NVIC helpers usable by any Cortex-M KHAL.
//!
//! The helpers operate on raw `u16` interrupt numbers and read/write
//! the NVIC register block directly. They are parameterised on
//! `PRIO_BITS` (the implementation's `NVIC_PRIO_BITS` constant from
//! the PAC) and convert between the SCARS priority convention
//! (higher value = higher priority, range `0..=MAX_INTERRUPT_PRIORITY`)
//! and the Cortex-M hardware convention (lower value = higher
//! priority, MSB-aligned in an 8-bit register).

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m::peripheral::{NVIC, SCB};
use cortex_m::register::{basepri, primask};

/// Priority/threshold helpers parameterised on the implementation's
/// `NVIC_PRIO_BITS`.
pub struct Nvic<const PRIO_BITS: u8>;

impl<const PRIO_BITS: u8> Nvic<PRIO_BITS> {
    pub const MAX_PRIO: u8 = (1u8 << PRIO_BITS) - 1;
    const PRIO_SHIFT: u8 = 8 - PRIO_BITS;

    /// The highest SCARS interrupt priority, hardware priority 1:
    /// BASEPRI 0 masks nothing, so no BASEPRI value masks hardware
    /// priority 0.
    pub const MAX_INTERRUPT_PRIORITY: u8 = Self::MAX_PRIO - 1;

    #[inline]
    pub fn get_priority(interrupt_number: u16) -> u8 {
        let raw = unsafe { (*NVIC::PTR).ipr[interrupt_number as usize].read() };
        Self::MAX_PRIO - (raw >> Self::PRIO_SHIFT)
    }

    #[inline]
    pub fn set_priority(interrupt_number: u16, prio: u8) -> u8 {
        let old = Self::get_priority(interrupt_number);
        let raw = (Self::MAX_PRIO - prio) << Self::PRIO_SHIFT;
        unsafe {
            (*NVIC::PTR).ipr[interrupt_number as usize].write(raw);
        }
        old
    }

    /// The threshold in BASEPRI; `None` while BASEPRI is 0.
    #[inline]
    pub fn get_threshold() -> Option<u8> {
        match basepri::read() >> Self::PRIO_SHIFT {
            0 => None,
            raw => Some(Self::MAX_PRIO - raw),
        }
    }

    /// `Some(t)`, `t` at most `MAX_INTERRUPT_PRIORITY`, writes BASEPRI
    /// at hardware priority `MAX_PRIO - t`, which masks that priority
    /// and every less urgent one; `None` writes BASEPRI 0, which masks
    /// nothing.
    #[inline]
    pub fn set_threshold(threshold: Option<u8>) {
        let raw = match threshold {
            Some(threshold) => (Self::MAX_PRIO - threshold) << Self::PRIO_SHIFT,
            None => 0,
        };
        unsafe {
            basepri::write(raw);
        }
    }
}

#[inline]
pub fn enable(interrupt_number: u16) {
    unsafe {
        (*NVIC::PTR).iser[(interrupt_number >> 5) as usize].write(1 << (interrupt_number & 31));
    }
}

#[inline]
pub fn disable(interrupt_number: u16) {
    unsafe {
        (*NVIC::PTR).icer[(interrupt_number >> 5) as usize].write(1 << (interrupt_number & 31));
    }
}

#[inline]
pub fn unpend(interrupt_number: u16) {
    unsafe {
        (*NVIC::PTR).icpr[(interrupt_number >> 5) as usize].write(1 << (interrupt_number & 31));
    }
}

/// Returns the currently-active exception number minus the 16-entry
/// system-handler offset, i.e. the IRQ number that fired. Read from
/// ICSR.VECTACTIVE.
#[inline]
pub fn active_irq() -> u16 {
    let icsr = unsafe { (*SCB::PTR).icsr.read() };
    (icsr & 0x1FF) as u16 - 16
}

#[inline]
pub fn interrupts_enabled() -> bool {
    primask::read().is_active()
}

/// Mask interrupts on the calling core (PRIMASK); `true` when they were
/// enabled before. The raw operation under `acquire_local_lock`, which
/// counts the nesting.
#[inline]
pub fn mask_interrupts() -> bool {
    let was = interrupts_enabled();
    cortex_m::interrupt::disable();
    was
}

/// Unmask interrupts on the calling core when `restore_state` is
/// `true`, the value a `mask_interrupts` returned; `false` leaves them
/// masked.
#[inline]
pub fn restore_interrupts(restore_state: bool) {
    if restore_state {
        unsafe { cortex_m::interrupt::enable() }
        // The preempt-lock release path pends PendSV *inside* this masked
        // region, so the context switch can only happen at this unmask.
        // `dsb` ensures the (device-memory) ICSR pending-bit store has
        // completed; `isb` then flushes the pipeline so the now-pending
        // PendSV is taken before any following instruction.
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

/// Mask interrupts on the calling core and count the nesting in
/// `depth`; the outermost call saves in `saved` whether interrupts were
/// enabled. `depth` and `saved` are the calling core's own, read and
/// written by that core alone with interrupts masked, so `Relaxed`
/// loads and stores suffice.
///
/// # Safety
/// The caller pairs the call with one later `release_local_lock` on the
/// same core over the same `depth` and `saved`.
#[inline]
pub unsafe fn acquire_local_lock(depth: &AtomicU32, saved: &AtomicBool) {
    let was_enabled = mask_interrupts();
    let nesting = depth.load(Ordering::Relaxed);
    if nesting == 0 {
        saved.store(was_enabled, Ordering::Relaxed);
    }
    depth.store(nesting + 1, Ordering::Relaxed);
}

/// Release one acquisition of the local lock counted in `depth`; the
/// last restores the state in `saved`. Panics when the lock is not held.
///
/// # Safety
/// Pairs with an earlier `acquire_local_lock` on the same core over the
/// same `depth` and `saved` that no other release has paired with.
#[inline]
pub unsafe fn release_local_lock(depth: &AtomicU32, saved: &AtomicBool) {
    let nesting = depth.load(Ordering::Relaxed);
    if nesting == 0 {
        panic!("release_local_lock without acquire_local_lock");
    }
    let nesting = nesting - 1;
    depth.store(nesting, Ordering::Relaxed);
    if nesting == 0 {
        restore_interrupts(saved.load(Ordering::Relaxed));
    }
}
