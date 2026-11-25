//! Lock tracking, for debugging locks: the locks each context holds, which
//! the fault report lists.
//!
//! Every thread and interrupt handler keeps a [`LockTracker`] of [`SLOTS`]
//! entries. A nesting ceiling section, a preempt lock section, an interrupt
//! lock section or guard, and a spin lock guard track themselves in the
//! tracker of the context that takes them through [`track`], with the
//! location of the call that took them, and clear their slot through
//! [`untrack`]. An event handler tracks its locks in the tracker of the
//! interrupt handler it runs in. A lock taken before the core's scheduler
//! runs is not tracked.
//!
//! An acquisition that finds no free slot counts as unrecorded until its
//! release. A tracker is written only in its own context, and read by the
//! fault path on its core with the core's interrupts masked.
//!
//! The recorded location is `Location::caller()` at the acquisition. The
//! lock entry points, the `lock`, `try_lock`, `with` and `try_with` of the
//! lock traits, and the functions of [`crate::sync`] that take a lock,
//! `async` ones excepted, carry `#[track_caller]`, so the location is the
//! call that entered the first of them. A lock that an `async` function
//! of [`crate::sync`] or the drop of its future takes records its line in
//! [`crate::sync`]. A scoped ceiling lock and an inheritance lock keep the
//! location of their acquisition in a field of the lock, which the fault
//! report reads from the holder's lock lists, outside the tracker. A
//! guard released and taken again through `Unlock` records the location
//! of the call that took it.

use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::priority::PriorityOpt;
use core::cell::{Cell, UnsafeCell};
use core::panic::Location;
pub(crate) use scars_khal::fault::LockKind;

/// The slots of a context's tracker.
pub(crate) const SLOTS: usize = 8;

/// One tracked lock.
#[derive(Clone, Copy)]
pub(crate) struct TrackedLock {
    pub kind: LockKind,
    /// The lock's address; `None` for a section of a lock with no
    /// instance.
    pub address: Option<usize>,
    /// The ceiling of a nesting ceiling section.
    pub ceiling: PriorityOpt,
    /// The call that took the lock.
    pub location: &'static Location<'static>,
}

/// The locks one context holds.
pub(crate) struct LockTracker {
    /// The recorded locks. A slot is `Some` from the acquisition that
    /// fills it to the release of that acquisition.
    slots: UnsafeCell<[Option<TrackedLock>; SLOTS]>,
    /// Held acquisitions that found no free slot.
    unrecorded: Cell<u16>,
}

// SAFETY: `record` and `clear` write the tracker in its own context alone,
// and `for_each` copies it on the fault path of its core, with the core's
// interrupts masked, when no other context writes it.
unsafe impl Sync for LockTracker {}

impl LockTracker {
    pub(crate) const fn new() -> LockTracker {
        LockTracker {
            slots: UnsafeCell::new([None; SLOTS]),
            unrecorded: Cell::new(0),
        }
    }

    /// Record `lock` in a free slot; `None` when every slot is full.
    ///
    /// # Safety
    /// Called in the tracker's own context.
    unsafe fn record(&self, lock: TrackedLock) -> Option<u8> {
        // SAFETY: the caller's guarantee: no other access to the tracker
        // runs while its context does.
        let slots = unsafe { &mut *self.slots.get() };
        match slots.iter().position(Option::is_none) {
            Some(index) => {
                slots[index] = Some(lock);
                Some(index as u8)
            }
            None => {
                self.unrecorded.set(self.unrecorded.get() + 1);
                None
            }
        }
    }

    /// Clear the slot `record` returned, or count down an unrecorded
    /// acquisition.
    ///
    /// # Safety
    /// Called in the tracker's own context.
    unsafe fn clear(&self, index: Option<u8>) {
        match index {
            // SAFETY: as in `record`.
            Some(index) => unsafe { (*self.slots.get())[index as usize] = None },
            None => self.unrecorded.set(self.unrecorded.get() - 1),
        }
    }

    /// Calls `f` with each recorded lock, in slot order, and returns the
    /// count of unrecorded ones. Iterates a copy of the slots taken on
    /// entry, so a lock `f` tracks or untracks in the tracker's context
    /// leaves the iteration unchanged.
    ///
    /// # Safety
    /// The caller is the fault path on the tracker's core, with the core's
    /// interrupts masked.
    pub(crate) unsafe fn for_each(&self, f: &mut dyn FnMut(&TrackedLock)) -> u16 {
        // SAFETY: the caller's guarantee: no other context writes the
        // tracker, and the copy ends the read before `f` runs.
        let slots = unsafe { *self.slots.get() };
        let unrecorded = self.unrecorded.get();
        for lock in slots.iter().flatten() {
            f(lock)
        }
        unrecorded
    }
}

/// An acquisition's slot in its context's tracker, which its release
/// clears.
#[derive(Clone, Copy)]
pub(crate) struct TrackingSlot {
    /// The tracker of the acquiring context; null when the core's
    /// scheduler did not run yet.
    tracker: *const LockTracker,
    /// The slot's index; `None` for an unrecorded acquisition.
    index: Option<u8>,
}

impl TrackingSlot {
    /// The slot of an acquisition outside every tracker.
    pub(crate) const NONE: TrackingSlot = TrackingSlot {
        tracker: core::ptr::null(),
        index: None,
    };
}

/// Track `lock` in the calling context's tracker.
#[inline(never)]
pub(crate) fn track(lock: TrackedLock) -> TrackingSlot {
    if !Scheduler::is_initialized() {
        return TrackingSlot::NONE;
    }
    let tracker: *const LockTracker = match Scheduler::current_execution_context() {
        ExecutionContext::Interrupt(interrupt) => &interrupt.get_ref().lock_tracker,
        ExecutionContext::Thread(thread) => &thread.get_ref().lock_tracker,
    };
    TrackingSlot {
        tracker,
        // SAFETY: `tracker` is the calling context's.
        index: unsafe { (*tracker).record(lock) },
    }
}

/// Track a section of kind `kind`, at `ceiling` for a nesting ceiling
/// section, taken by the call the caller's location names.
#[track_caller]
#[inline(always)]
pub(crate) fn track_section(kind: LockKind, ceiling: PriorityOpt) -> TrackingSlot {
    track(TrackedLock {
        kind,
        address: None,
        ceiling,
        location: Location::caller(),
    })
}

/// Track a guard of kind `kind` on the lock at `address`, taken by the
/// call at `location`.
#[inline(always)]
pub(crate) fn track_guard(
    kind: LockKind,
    address: usize,
    location: &'static Location<'static>,
) -> TrackingSlot {
    track(TrackedLock {
        kind,
        address: Some(address),
        ceiling: PriorityOpt::none(),
        location,
    })
}

/// Clear `slot`, the slot of an acquisition the calling context
/// releases.
#[inline(never)]
pub(crate) fn untrack(slot: TrackingSlot) {
    if !slot.tracker.is_null() {
        // SAFETY: the release runs in the context of the acquisition:
        // section ends return to it, and the guards are `!Send` and
        // released before an interrupt or event handler returns. Its
        // tracker is `'static`.
        unsafe { (*slot.tracker).clear(slot.index) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preempt_section() -> TrackedLock {
        TrackedLock {
            kind: LockKind::Preempt,
            address: None,
            ceiling: PriorityOpt::none(),
            location: Location::caller(),
        }
    }

    #[test_case]
    fn a_lock_tracked_during_the_iteration_leaves_it_unchanged() {
        let tracker = LockTracker::new();
        // SAFETY: the tracker is this test's own, used in its context alone.
        unsafe {
            tracker.record(preempt_section());
            tracker.record(preempt_section());
            let mut seen = 0;
            let unrecorded = tracker.for_each(&mut |_| {
                let index = tracker.record(preempt_section());
                tracker.clear(index);
                seen += 1;
            });
            assert_eq!(seen, 2);
            assert_eq!(unrecorded, 0);
        }
    }
}
