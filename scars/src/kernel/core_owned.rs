//! [`CoreOwnedU64`]: a 64-bit value written by one core, its owner, and
//! read by any core without a lock.
//!
//! On a target with 64-bit atomics the value is one `AtomicU64`, written
//! by read-modify-write. Elsewhere it is two 32-bit halves and a sequence
//! word, native atomics on every supported core. The owner writes those
//! under its local lock: no other context of the core runs inside a
//! write, so a reader on the owner core never waits for a write it
//! preempted. A reader retries while a write is in progress on the owner
//! core.

#[cfg(any(not(target_has_atomic = "64"), test))]
use crate::kernel::hal::{acquire_local_lock, release_local_lock};
#[cfg(all(target_has_atomic = "64", not(test)))]
use crate::sync::atomic::AtomicU64;
use crate::sync::atomic::Ordering;
#[cfg(any(not(target_has_atomic = "64"), test))]
use crate::sync::atomic::{AtomicU32, fence};

/// A 64-bit value written by its owner core and read by any core. The
/// owner is the core whose state the value is; the type does not record
/// it.
#[cfg(all(target_has_atomic = "64", not(test)))]
pub(crate) struct CoreOwnedU64 {
    /// Written by the owner alone, by read-modify-write, so a write from a
    /// context that preempted another write of the owner core lands whole.
    /// `Relaxed`: each access is one atomic access to this word and orders
    /// no other memory.
    value: AtomicU64,
}

#[cfg(all(target_has_atomic = "64", not(test)))]
impl CoreOwnedU64 {
    pub(crate) const fn new(value: u64) -> Self {
        CoreOwnedU64 {
            value: AtomicU64::new(value),
        }
    }

    /// The value. Any core.
    pub(crate) fn load(&self) -> u64 {
        self.value.load(Ordering::Relaxed)
    }

    /// Add `delta`, wrapping. The owner core alone.
    pub(crate) fn add(&self, delta: u64) {
        self.value.fetch_add(delta, Ordering::Relaxed);
    }

    /// Store `value` and return the previous one. The owner core alone.
    pub(crate) fn replace(&self, value: u64) -> u64 {
        self.value.swap(value, Ordering::Relaxed)
    }
}

/// A 64-bit value written by its owner core and read by any core. The
/// owner is the core whose state the value is; the type does not record
/// it.
#[cfg(any(not(target_has_atomic = "64"), test))]
pub(crate) struct CoreOwnedU64 {
    /// Even while the halves hold one value. Written by the owner alone,
    /// under its local lock: odd before the halves are written, even
    /// again after. The even store is `Release`, which pairs with the
    /// `Acquire` load of `load`.
    sequence: AtomicU32,
    /// The low 32 bits. Written by the owner between the odd and even
    /// stores of `sequence`.
    low: AtomicU32,
    /// The high 32 bits, written as `low`.
    high: AtomicU32,
}

#[cfg(any(not(target_has_atomic = "64"), test))]
impl CoreOwnedU64 {
    pub(crate) const fn new(value: u64) -> Self {
        CoreOwnedU64 {
            sequence: AtomicU32::new(0),
            low: AtomicU32::new(value as u32),
            high: AtomicU32::new((value >> 32) as u32),
        }
    }

    /// The value. Any core; retries while the owner writes.
    pub(crate) fn load(&self) -> u64 {
        loop {
            // Acquire: pairs with the even `Release` store of `write`, so
            // the halves read below are at least that write's.
            let sequence = self.sequence.load(Ordering::Acquire);
            if sequence % 2 == 1 {
                core::hint::spin_loop();
                continue;
            }
            let low = self.low.load(Ordering::Relaxed);
            let high = self.high.load(Ordering::Relaxed);
            // Acquire fence: pairs with the `Release` fence of `write`,
            // so a write that landed in the halves read above shows in
            // the sequence read below.
            fence(Ordering::Acquire);
            if self.sequence.load(Ordering::Relaxed) == sequence {
                return (u64::from(high) << 32) | u64::from(low);
            }
        }
    }

    /// Add `delta`, wrapping. The owner core alone.
    pub(crate) fn add(&self, delta: u64) {
        self.write(|value| value.wrapping_add(delta));
    }

    /// Store `value` and return the previous one. The owner core alone.
    pub(crate) fn replace(&self, value: u64) -> u64 {
        let mut previous = 0;
        self.write(|old| {
            previous = old;
            value
        });
        previous
    }

    /// Replace the value with `f` of it, under the local lock. The owner
    /// core alone, which is the one writer, so its reads of the halves
    /// need no sequence check.
    fn write(&self, f: impl FnOnce(u64) -> u64) {
        // SAFETY: released at the end of this function, on this core.
        unsafe { acquire_local_lock() };
        let sequence = self.sequence.load(Ordering::Relaxed);
        let old = (u64::from(self.high.load(Ordering::Relaxed)) << 32)
            | u64::from(self.low.load(Ordering::Relaxed));
        let new = f(old);
        self.sequence
            .store(sequence.wrapping_add(1), Ordering::Relaxed);
        // Release fence: pairs with the `Acquire` fence of `load`, so a
        // reader that sees either half written also sees the odd sequence.
        fence(Ordering::Release);
        self.low.store(new as u32, Ordering::Relaxed);
        self.high.store((new >> 32) as u32, Ordering::Relaxed);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
        // SAFETY: pairs with the acquisition above.
        unsafe { release_local_lock() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn a_value_spanning_both_halves_reads_back() {
        let value = CoreOwnedU64::new(0x1234_5678_9abc_def0);
        assert_eq!(value.load(), 0x1234_5678_9abc_def0);
    }

    #[test_case]
    fn add_carries_into_the_high_half() {
        let value = CoreOwnedU64::new(0xffff_ffff);
        value.add(1);
        assert_eq!(value.load(), 0x1_0000_0000);
        value.add(u64::MAX);
        assert_eq!(value.load(), 0xffff_ffff);
    }

    #[test_case]
    fn replace_returns_the_previous_value() {
        let value = CoreOwnedU64::new(7);
        assert_eq!(value.replace(0x2_0000_0003), 7);
        assert_eq!(value.load(), 0x2_0000_0003);
    }
}
