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
//! The kernel owns every doorbell bit of both cores. The inter-core FIFO
//! serves the boot-ROM launch handshake in `multicore` alone.

use crate::pac;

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
/// then pends the local PendSV. The clear precedes the pend: a ring
/// after the clear asserts `SIO_IRQ_BELL` again, and the state of a
/// ring before it was complete before its doorbell write, so the
/// PendSV pended here observes it.
#[unsafe(no_mangle)]
extern "C" fn _scars_rp2350_sio_bell_irq() {
    let sio = unsafe { &*pac::SIO::ptr() };
    sio.doorbell_in_clr()
        .write(|w| unsafe { w.doorbell_in_clr().bits(ALL_DOORBELLS) });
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
