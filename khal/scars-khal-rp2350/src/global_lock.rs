//! The global lock: one lock for the chip that excludes the other core,
//! re-entrant on the holding core. `CoreController::acquire_global_lock`
//! and its siblings expose it; the kernel's spin locks and the
//! `critical-section` implementation take it. Every caller has
//! interrupts masked on its core from before its acquisition until
//! after the matching release.
//!
//! `OWNER` is claimed by compare-exchange in SRAM, where the bus
//! fabric's global exclusive monitor makes the M33's exclusive accesses
//! atomic across the cores once `enable_global_exclusives` has run on
//! each. No SIO hardware spinlock is claimed.

use crate::{pac, sio_cpuid};
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};

/// Route the calling core's exclusive accesses to the global exclusive
/// monitor by setting its `ACTLR.EXTEXCLALL`. The M33's default memory
/// map makes SRAM non-shareable, and an exclusive access to
/// non-shareable memory consults the core's local monitor alone; with
/// the bit set, every exclusive access consults the global monitor
/// too, which excludes the other core's `LDREX`/`STREX` pairs on the
/// same address. Each core runs this before its first atomic
/// read-modify-write on memory the other core reaches.
pub(crate) fn enable_global_exclusives() {
    // SAFETY: `ACTLR` is the calling core's own register on its private
    // peripheral bus; `EXTEXCLALL` selects which monitors its exclusive
    // accesses consult, and changes no other state.
    unsafe { &*pac::PPB::ptr() }
        .actlr()
        .modify(|_, w| w.extexclall().set_bit());
}

/// `OWNER` while no core holds the lock.
const UNOWNED: u8 = u8::MAX;

/// The core holding the lock, or `UNOWNED`. Moved from `UNOWNED` to a
/// core's id by that core's outermost acquisition, with `Acquire`, and
/// back by its outermost release, with `Release`, which pair with each
/// other. A core reads its own id here only while it holds the lock.
static OWNER: AtomicU8 = AtomicU8::new(UNOWNED);

/// Acquisitions the owner holds. Read and written by the owner alone,
/// under the lock; `Relaxed`, since `OWNER`'s claim and release order
/// it between owners.
static DEPTH: AtomicU32 = AtomicU32::new(0);

/// Take the lock, spinning while the other core holds it.
///
/// # Safety
/// As `CoreController::acquire_global_lock`: the caller holds the local
/// lock across the acquisition and its release.
pub(crate) unsafe fn acquire() {
    let core = sio_cpuid();
    // `Relaxed`: only this core writes its id, in program order before
    // this read.
    if OWNER.load(Ordering::Relaxed) != core {
        while OWNER
            .compare_exchange_weak(UNOWNED, core, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }
    DEPTH.store(DEPTH.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
}

/// Take the lock unless the other core holds it.
///
/// # Safety
/// As `acquire`, for a call that returns `true`.
pub(crate) unsafe fn try_acquire() -> bool {
    let core = sio_cpuid();
    // `Relaxed`: as in `acquire`.
    if OWNER.load(Ordering::Relaxed) != core
        && OWNER
            .compare_exchange(UNOWNED, core, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
    {
        return false;
    }
    DEPTH.store(DEPTH.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    true
}

/// Release one acquisition; the outermost frees the lock for the other
/// core. Panics when the calling core does not hold the lock.
///
/// # Safety
/// As `CoreController::release_global_lock`: pairs with an earlier
/// acquisition on the same core, under the local lock.
pub(crate) unsafe fn release() {
    // `Relaxed`: as in `acquire`.
    if OWNER.load(Ordering::Relaxed) != sio_cpuid() {
        panic!("release_global_lock without acquire_global_lock");
    }
    let depth = DEPTH.load(Ordering::Relaxed) - 1;
    DEPTH.store(depth, Ordering::Relaxed);
    if depth == 0 {
        OWNER.store(UNOWNED, Ordering::Release);
    }
}
