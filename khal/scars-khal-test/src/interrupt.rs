use crate::{TestHal, hal};
use core::sync::atomic::Ordering;
use scars_khal::*;

pub const MAX_INTERRUPT_PRIORITY: u8 =
    <TestHal as InterruptController>::MAX_INTERRUPT_PRIORITY as u8;
pub const MAX_INTERRUPT: usize = <TestHal as InterruptController>::MAX_INTERRUPT_NUMBER;

pub struct InterruptClaim {
    interrupt_number: u16,
    /// The controller's threshold before the claim, in its encoding.
    restore_threshold: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number
    }
}

/// Highest-priority enabled pending IRQ above the current threshold.
///
/// Identical selection logic to the simulator's controller, minus the
/// signal delivery: the harness never dispatches on its own, the test
/// drives delivery through [`crate::pump`].
pub(crate) fn find_runnable() -> Option<u16> {
    let ic = hal();
    let pending = ic.pending.load(Ordering::SeqCst);
    let threshold = ic.threshold.load(Ordering::SeqCst);
    let mut best: Option<(u16, u8)> = None;
    let mut bits = pending;
    while bits != 0 {
        let i = bits.trailing_zeros() as usize;
        bits &= !(1u32 << i);
        if i > MAX_INTERRUPT {
            break;
        }
        if !ic.enable[i].load(Ordering::SeqCst) {
            continue;
        }
        let prio = ic.priority[i].load(Ordering::SeqCst);
        if prio < threshold {
            continue;
        }
        if best.is_none_or(|(_, p)| prio > p) {
            best = Some((i as u16, prio));
        }
    }
    best.map(|(i, _)| i)
}

/// Pend virtual interrupt `n`.
///
/// Records the pending bit only. Unlike the simulator there is no
/// asynchronous delivery: the test makes the kernel observe the IRQ by
/// calling [`crate::pump`].
pub fn pend_interrupt(n: u16) {
    hal().pending.fetch_or(1u32 << (n as u32), Ordering::SeqCst);
}

impl InterruptController for TestHal {
    const MAX_INTERRUPT_PRIORITY: usize = 7;
    const MAX_INTERRUPT_NUMBER: usize = crate::NUM_IRQ - 1;
    const KERNEL_INTERRUPTS: &'static [u16] = &[];
    type InterruptClaim = InterruptClaim;

    fn get_interrupt_priority(interrupt_number: u16) -> u8 {
        hal().priority[interrupt_number as usize].load(Ordering::SeqCst)
    }

    unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        hal().priority[interrupt_number as usize].swap(prio, Ordering::SeqCst)
    }

    #[inline(always)]
    fn get_interrupt_threshold() -> Option<u8> {
        hal().threshold.load(Ordering::SeqCst).checked_sub(1)
    }

    #[inline(always)]
    unsafe fn set_interrupt_threshold(threshold: Option<u8>) {
        hal().threshold.store(
            threshold.map_or(0, |threshold| threshold + 1),
            Ordering::SeqCst,
        );
    }

    unsafe fn claim_interrupt() -> InterruptClaim {
        let interrupt_number = find_runnable().expect("claim_interrupt with no runnable IRQ");
        let ic = hal();
        ic.pending
            .fetch_and(!(1u32 << (interrupt_number as u32)), Ordering::SeqCst);
        let interrupt_prio = ic.priority[interrupt_number as usize].load(Ordering::SeqCst);
        let restore_threshold = ic.threshold.swap(interrupt_prio + 1, Ordering::SeqCst);
        InterruptClaim {
            interrupt_number,
            restore_threshold,
        }
    }

    unsafe fn complete_interrupt(claim: InterruptClaim) {
        hal()
            .threshold
            .store(claim.restore_threshold, Ordering::SeqCst);
    }

    fn enable_interrupt(interrupt_number: u16) {
        hal().enable[interrupt_number as usize].store(true, Ordering::SeqCst);
    }

    fn disable_interrupt(interrupt_number: u16) {
        hal().enable[interrupt_number as usize].store(false, Ordering::SeqCst);
    }

    #[inline(always)]
    fn interrupt_status() -> bool {
        hal().interrupts_enabled.load(Ordering::SeqCst)
    }

    unsafe fn acquire_local_lock() {
        let was_enabled = hal().interrupts_enabled.swap(false, Ordering::SeqCst);
        let nesting = hal().local_lock_depth.load(Ordering::SeqCst);
        if nesting == 0 {
            hal().local_lock_saved.store(was_enabled, Ordering::SeqCst);
        }
        hal().local_lock_depth.store(nesting + 1, Ordering::SeqCst);
    }

    unsafe fn release_local_lock() {
        let nesting = hal().local_lock_depth.load(Ordering::SeqCst);
        if nesting == 0 {
            panic!("release_local_lock without acquire_local_lock");
        }
        let nesting = nesting - 1;
        hal().local_lock_depth.store(nesting, Ordering::SeqCst);
        if nesting == 0 && hal().local_lock_saved.load(Ordering::SeqCst) {
            hal().interrupts_enabled.store(true, Ordering::SeqCst);
        }
    }

    fn local_lock_depth() -> u32 {
        hal().local_lock_depth.load(Ordering::SeqCst)
    }
}
