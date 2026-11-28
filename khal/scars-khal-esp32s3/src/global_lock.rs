//! The global lock: one lock for the chip that excludes the other core,
//! re-entrant on the holding core. `CoreController::acquire_global_lock`
//! and its siblings expose it; the kernel's spin locks and the
//! `critical-section` implementation take it. Every caller has
//! interrupts masked on its core from before its acquisition until
//! after the matching release.
//!
//! `OWNER` is claimed by compare-exchange in internal SRAM, where the
//! cores' `S32C1I` conditional stores are atomic against each other.

use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use scars_arch_xtensa::core_id;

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
    let core = core_id() as u8;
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
    let core = core_id() as u8;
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
    if OWNER.load(Ordering::Relaxed) != core_id() as u8 {
        panic!("release_global_lock without acquire_global_lock");
    }
    let depth = DEPTH.load(Ordering::Relaxed) - 1;
    DEPTH.store(depth, Ordering::Relaxed);
    if depth == 0 {
        OWNER.store(UNOWNED, Ordering::Release);
    }
}
