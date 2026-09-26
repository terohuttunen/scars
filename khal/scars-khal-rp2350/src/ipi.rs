//! Cross-core inter-processor interrupt over the SIO doorbells.
//!
//! `pend_service_call_on(other)` in `context::CoreController` calls
//! [`ring`] to signal the sibling core. A bit written to
//! `DOORBELL_OUT_SET` sets it in the sibling's `DOORBELL_IN`, whose
//! `SIO_IRQ_BELL` stays asserted while any bit is set. The trampoline at
//! the bottom of this file clears the core's incoming doorbells and
//! pends a local PendSV; the kernel's service-call dispatcher then
//! processes whatever the ringing core queued for the target (its
//! `deferred_work_queue`, its pending event handlers). The doorbell
//! carries no payload.
//!
//! Ringing a doorbell that is already set leaves it set, so a ring never
//! waits, from any context, and the rings made before the target's
//! handler clears the doorbell merge into one dispatch.
//!
//! Core 1 also ends the run through core 0's doorbell: the debugger
//! services the semihosting of core 0 alone, so [`exit_through_core0`]
//! hands core 0 the exit code, and core 0's handler exits with it.
//!
//! The kernel owns every doorbell bit of both cores. The inter-core FIFO
//! serves the boot-ROM launch handshake in `multicore` alone.

use crate::pac;
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// Set by core 1's `exit_through_core0`, read by core 0's doorbell
/// handler. Its `Release` store and the handler's `Acquire` load pair,
/// so the handler reads `EXIT_CODE` as stored.
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// The code core 1 exits with, stored before `EXIT_REQUESTED` is set.
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

/// End the run with `exit_code` from core 1: publish it to core 0, ring
/// core 0's doorbell, and park with interrupts disabled. Core 0's
/// doorbell handler exits with the code once its interrupts admit it.
pub(crate) fn exit_through_core0(exit_code: i32) -> ! {
    EXIT_CODE.store(exit_code, Ordering::Relaxed);
    EXIT_REQUESTED.store(true, Ordering::Release);
    ring();
    cortex_m::interrupt::disable();
    loop {
        cortex_m::asm::wfe();
    }
}

/// The doorbell bit a ring sets on the sibling core.
const SERVICE_CALL_DOORBELL: u8 = 1 << 0;

/// Every doorbell bit of a core.
const ALL_DOORBELLS: u8 = u8::MAX;

/// Ring the sibling core's doorbell. Never blocks. The caller has
/// published whatever kernel state the receiver should observe
/// (typically a `deferred_work_queue` push with its release ordering).
/// The DSB completes those writes before the doorbell write, so the
/// target's `SIO_IRQ_BELL` entry does not outrun them.
pub(crate) fn ring() {
    let sio = unsafe { &*pac::SIO::ptr() };
    cortex_m::asm::dsb();
    sio.doorbell_out_set()
        .write(|w| unsafe { w.doorbell_out_set().bits(SERVICE_CALL_DOORBELL) });
}

/// Clear the doorbells of both cores. From core 0 while core 1 is held
/// in the boot ROM, before either core enables `SIO_IRQ_BELL`, so a
/// doorbell left set by an earlier run does not dispatch a service call
/// before the core's scheduler exists.
pub(crate) fn clear_doorbells() {
    let sio = unsafe { &*pac::SIO::ptr() };
    sio.doorbell_in_clr()
        .write(|w| unsafe { w.doorbell_in_clr().bits(ALL_DOORBELLS) });
    sio.doorbell_out_clr()
        .write(|w| unsafe { w.doorbell_out_clr().bits(ALL_DOORBELLS) });
}

/// Rust half of the SIO doorbell IRQ. Clears the incoming doorbells,
/// then exits with core 1's code when it requested the exit, and pends
/// the local PendSV otherwise. The clear precedes the pend: a ring
/// after the clear asserts `SIO_IRQ_BELL` again, and the state of a
/// ring before it was complete before its doorbell write, so the
/// PendSV pended here observes it.
#[unsafe(no_mangle)]
extern "C" fn _scars_rp2350_sio_bell_irq() {
    let sio = unsafe { &*pac::SIO::ptr() };
    sio.doorbell_in_clr()
        .write(|w| unsafe { w.doorbell_in_clr().bits(ALL_DOORBELLS) });
    // `Acquire` pairs with `exit_through_core0`'s `Release` store. Only
    // core 1 sets it, and its ring reaches core 0 alone.
    if EXIT_REQUESTED.load(Ordering::Acquire) {
        scars_arch_cortex_m::on_exit(EXIT_CODE.load(Ordering::Relaxed));
    }
    scars_arch_cortex_m::pend_service_call();
}

/// SIO_IRQ_BELL — naked trampoline. Calls the Rust handler then
/// returns through the normal IRQ exit path. No `b _switch_context`:
/// the context switch (if any) happens later when PendSV fires.
#[unsafe(naked)]
#[unsafe(export_name = "SIO_IRQ_BELL")]
#[unsafe(link_section = ".SIO_IRQ_BELL.user")]
pub unsafe extern "C" fn sio_irq_bell() {
    core::arch::naked_asm!(
        "push   {{r4, lr}}", // r4 for alignment
        "bl     _scars_rp2350_sio_bell_irq",
        "pop    {{r4, lr}}",
        "bx     lr",
    );
}
