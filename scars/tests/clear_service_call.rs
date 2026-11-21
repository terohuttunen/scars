//! `CoreController::clear_service_call` removes a pending service call.
//! With interrupts masked, each round pends the service call, clears
//! it, and reads PendSV's pending state after each.
#![no_std]
#![no_main]

use scars::kernel::exception::set_fault_hook;
use scars::khal::HAL;
use scars::sync::InterruptLock;
use scars_khal::CoreController;

/// `ICSR.PENDSVSET`: reads as the PendSV exception's pending state.
const ICSR: *const u32 = 0xE000_ED04 as *const u32;
const PENDSVSET: u32 = 1 << 28;

const ROUNDS: u32 = 100;

fn pendsv_pending() -> bool {
    // SAFETY: a read of the interrupt control state.
    unsafe { ICSR.read_volatile() & PENDSVSET != 0 }
}

#[scars::init]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    let mut pended = 0;
    let mut cleared = 0;
    for _ in 0..ROUNDS {
        // Masked, PendSV stays pending until the clear.
        let (after_pend, after_clear) = <InterruptLock>::with(|_| {
            HAL::pend_service_call();
            let after_pend = pendsv_pending();
            HAL::clear_service_call();
            (after_pend, pendsv_pending())
        });
        pended += after_pend as u32;
        cleared += !after_clear as u32;
    }
    scars::printkln!(
        "pending after pend: {}/{}, cleared after clear: {}/{}",
        pended,
        ROUNDS,
        cleared,
        ROUNDS
    );
    assert_eq!(pended, ROUNDS);
    assert_eq!(cleared, ROUNDS);
    scars_test::test_succeed()
}
