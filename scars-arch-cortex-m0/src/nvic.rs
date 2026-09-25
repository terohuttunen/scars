//! NVIC helpers for Cortex-M0 (ARMv6-M).
//!
//! ARMv6-M has no `BASEPRI`, only `PRIMASK` (global enable/disable),
//! so the kernel's "interrupt threshold" abstraction degrades to a
//! binary mask on this architecture:
//!
//! - `set_threshold(None)` clears `PRIMASK`: no masking.
//! - `set_threshold(Some(_))` sets `PRIMASK`. All maskable IRQs are
//!   suppressed for the duration of the critical section, hardware
//!   priority 0 included.
//!
//! The kernel's invariant is that scars-internal exceptions (SVCall,
//! PendSV, TIM2) all run at the lowest NVIC priority, and higher
//! priorities are reserved for user IRQs. Because we cannot
//! selectively mask by priority, kernel critical sections briefly
//! suppress every IRQ — over-restrictive but correct.
//!
//! PRIMASK is the sole source of truth: `get_threshold` reads it and
//! reports either `None` (unmasked) or `Some(0)` (masked). The kernel
//! only uses get/set as a save/restore pair, so `set(get())` is
//! idempotent and that's all the round-trip we need. The per-thread
//! `Context.primask` field saves/restores the bit across thread
//! switches, mirroring how the M3+ crate stores `basepri`.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m::peripheral::{NVIC, SCB};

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

    #[inline]
    pub fn get_threshold() -> Option<u8> {
        if cortex_m::register::primask::read().is_active() {
            None
        } else {
            Some(0)
        }
    }

    #[inline]
    pub fn set_threshold(threshold: Option<u8>) {
        match threshold {
            None => unsafe { cortex_m::interrupt::enable() },
            Some(_) => cortex_m::interrupt::disable(),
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
