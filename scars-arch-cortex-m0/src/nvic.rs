//! NVIC helpers for Cortex-M0 (ARMv6-M).
//!
//! ARMv6-M has no `BASEPRI`, only `PRIMASK` (global enable/disable),
//! so the kernel's "interrupt threshold" abstraction degrades to a
//! binary mask on this architecture:
//!
//! - `set_threshold(None)` clears the threshold.
//! - `set_threshold(Some(_))` sets it. All maskable IRQs are
//!   suppressed while it is set, hardware priority 0 included.
//!
//! The kernel's invariant is that scars-internal exceptions (SVCall,
//! PendSV, TIM2) all run at the lowest NVIC priority, and higher
//! priorities are reserved for user IRQs. Because we cannot
//! selectively mask by priority, kernel critical sections briefly
//! suppress every IRQ — over-restrictive but correct.
//!
//! PRIMASK also carries the local lock, so the threshold is kept in
//! `THRESHOLD_MASKED`, and PRIMASK masks while the threshold is set
//! or the local lock is held: either releases its mask only when the
//! other holds none, in whatever order the two are released.
//! `get_threshold` reports the threshold, `Some(0)` while it is set and
//! `None` while it is not; the kernel uses get and set as a
//! save/restore pair, so that is the whole round-trip it needs.
//!
//! A thread switch runs at the tail of a kernel exception, at the
//! lowest priority, which the threshold masks: at a switch the
//! threshold is clear, no local lock is held, and PRIMASK is 0. The
//! per-thread `Context.primask` field saves and restores PRIMASK across
//! switches, mirroring how the M3+ crate stores `basepri`.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m::peripheral::{NVIC, SCB};

/// Whether the interrupt threshold is set. Written by `set_threshold`
/// alone. The core's one copy, read and written on that core alone, so
/// `Relaxed` suffices.
static THRESHOLD_MASKED: AtomicBool = AtomicBool::new(false);

/// 2-priority-bit NVIC math. Cortex-M0 reserves the upper 2 bits of
/// the 8-bit priority byte; we keep the same scars convention
/// (higher numeric value = higher priority) as the M3+ helper.
pub struct Nvic<const PRIO_BITS: u8>;

impl<const PRIO_BITS: u8> Nvic<PRIO_BITS> {
    pub const MAX_PRIO: u8 = (1u8 << PRIO_BITS) - 1;
    const PRIO_SHIFT: u8 = 8 - PRIO_BITS;

    /// The highest SCARS interrupt priority, hardware priority 0, which
    /// PRIMASK masks.
    pub const MAX_INTERRUPT_PRIORITY: u8 = Self::MAX_PRIO;

    #[inline]
    pub fn get_priority(interrupt_number: u16) -> u8 {
        // ARMv6-M: NVIC IPR is `[u32; 8]` with 4 IRQ priority bytes
        // packed per word.
        let n = interrupt_number as usize;
        let word = n >> 2;
        let shift = (n & 3) * 8;
        let raw_byte = unsafe { ((*NVIC::PTR).ipr[word].read() >> shift) as u8 };
        Self::MAX_PRIO - (raw_byte >> Self::PRIO_SHIFT)
    }

    #[inline]
    pub fn set_priority(interrupt_number: u16, prio: u8) -> u8 {
        let old = Self::get_priority(interrupt_number);
        let raw_byte = (Self::MAX_PRIO - prio) << Self::PRIO_SHIFT;
        let n = interrupt_number as usize;
        let word = n >> 2;
        let shift = (n & 3) * 8;
        unsafe {
            let cur = (*NVIC::PTR).ipr[word].read();
            let new = (cur & !(0xFFu32 << shift)) | ((raw_byte as u32) << shift);
            (*NVIC::PTR).ipr[word].write(new);
        }
        old
    }

    /// The threshold: `Some(0)` while it is set, `None` while it is
    /// not.
    #[inline]
    pub fn get_threshold() -> Option<u8> {
        THRESHOLD_MASKED.load(Ordering::Relaxed).then_some(0)
    }

    /// Set the threshold for `Some` and clear it for `None`. `Some`
    /// masks interrupts; `None` unmasks them unless the local lock
    /// counted in `depth` is held.
    #[inline]
    pub fn set_threshold(threshold: Option<u8>, depth: &AtomicU32) {
        match threshold {
            Some(_) => {
                // Masked before the threshold reads as set, so no
                // interrupt runs with the threshold set and unmasked.
                cortex_m::interrupt::disable();
                THRESHOLD_MASKED.store(true, Ordering::Relaxed);
            }
            None => {
                THRESHOLD_MASKED.store(false, Ordering::Relaxed);
                if depth.load(Ordering::Relaxed) == 0 {
                    // SAFETY: neither the threshold nor the local lock
                    // masks interrupts any longer.
                    unsafe { cortex_m::interrupt::enable() };
                }
            }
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

#[inline]
pub fn active_irq() -> u16 {
    let icsr = unsafe { (*SCB::PTR).icsr.read() };
    (icsr & 0x1FF) as u16 - 16
}

#[inline]
pub fn interrupts_enabled() -> bool {
    cortex_m::register::primask::read().is_active()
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
    }
}

/// Mask interrupts on the calling core and count the nesting in
/// `depth`; the outermost call saves in `saved` whether interrupts were
/// enabled, counting interrupts the threshold alone masked as enabled.
/// `depth` and `saved` are the calling core's own, read and written by
/// that core alone with interrupts masked, so `Relaxed` loads and
/// stores suffice.
///
/// # Safety
/// The caller pairs the call with one later `release_local_lock` on the
/// same core over the same `depth` and `saved`.
#[inline]
pub unsafe fn acquire_local_lock(depth: &AtomicU32, saved: &AtomicBool) {
    let was_enabled = mask_interrupts();
    let nesting = depth.load(Ordering::Relaxed);
    if nesting == 0 {
        // The threshold keeps its own mask through `THRESHOLD_MASKED`.
        let threshold_masked = THRESHOLD_MASKED.load(Ordering::Relaxed);
        saved.store(was_enabled || threshold_masked, Ordering::Relaxed);
    }
    depth.store(nesting + 1, Ordering::Relaxed);
}

/// Release one acquisition of the local lock counted in `depth`; the
/// last unmasks interrupts when `saved` holds that they were enabled
/// and the threshold is clear. Panics when the lock is not held.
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
        restore_interrupts(
            saved.load(Ordering::Relaxed) && !THRESHOLD_MASKED.load(Ordering::Relaxed),
        );
    }
}
