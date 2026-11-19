use super::{InterruptBuilder, InterruptNumber, RawInterruptHandler};

use crate::kernel::hal::CoreId;
use crate::priority::Priority;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use static_cell::ConstStaticCell;

pub trait InterruptHandlerFn: FnMut() + Send + 'static {}

impl<F: FnMut() + Send + 'static> InterruptHandlerFn for F {}

/// Static interrupt handler container
///
/// The closure runs in the handler's interrupt context. A scoped ceiling
/// lock, an interrupt lock or a spin lock it holds at its return raises
/// `RuntimeError::LockHeldAtHandlerReturn`.
pub struct InterruptHandler<
    const PRIO: Priority,
    F: InterruptHandlerFn,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    handler: ConstStaticCell<RawInterruptHandler>,
    closure: UnsafeCell<MaybeUninit<F>>,
}

impl<const PRIO: Priority, F: InterruptHandlerFn, const CORE: CoreId>
    InterruptHandler<PRIO, F, CORE>
{
    /// Fails compilation where evaluated for a `PRIO` other than an
    /// interrupt priority up to `MAX_INTERRUPT_PRIORITY`.
    const PRIO_SUPPORTED: () = {
        assert!(
            PRIO.is_interrupt(),
            "Interrupt handler priority must be an interrupt priority"
        );
        assert!(
            PRIO.is_supported(),
            "Interrupt handler priority must be at most MAX_INTERRUPT_PRIORITY"
        );
    };

    /// `PRIO` must be an interrupt priority up to
    /// `MAX_INTERRUPT_PRIORITY`; any other fails to compile.
    pub const fn new() -> InterruptHandler<PRIO, F, CORE> {
        let () = Self::PRIO_SUPPORTED;
        InterruptHandler {
            handler: ConstStaticCell::new(RawInterruptHandler::new(PRIO, CORE)),
            closure: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// Claim the handler for interrupt `intnum` and return its builder.
    /// Panics on a second call.
    pub fn init(&'static self, intnum: InterruptNumber) -> InterruptBuilder<PRIO, F, CORE> {
        let handler = self.handler.take();
        // SAFETY: `closure` is `'static` and `closure_wrapper` casts the
        // pointer back to `F`.
        unsafe { handler.init(intnum, self.closure.get() as *const ()) };
        let closure = unsafe { &mut *self.closure.get() };
        InterruptBuilder::new(handler, closure)
    }

    /// Run the closure of the handler at `context_ptr`. The interrupt
    /// vector stores it erased; `_kernel_interrupt_handler` calls it
    /// through this signature.
    ///
    /// # Safety
    /// `context_ptr` points at the `'static` handler whose closure is an
    /// `F`, running in that handler's interrupt context.
    pub(crate) unsafe fn closure_wrapper(context_ptr: *const RawInterruptHandler) {
        let context = unsafe { &*context_ptr };
        let closure = unsafe { &mut *(context.closure_ptr() as *mut F) };

        // Call closure
        closure();
    }
}

/// `InterruptHandler::new` rejects a thread priority.
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::Priority;
/// use scars::interrupt::InterruptHandler;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = InterruptHandler::<{ Priority::thread(1) }, fn()>::new();
/// }
/// ```
#[cfg(doctest)]
struct NewRejectsPrio;

unsafe impl<const PRIO: Priority, F: InterruptHandlerFn, const CORE: CoreId> Sync
    for InterruptHandler<PRIO, F, CORE>
{
}

#[cfg(all(test, feature = "khal-test"))]
mod tests {
    use super::*;
    use crate::khal;
    use crate::sync::atomic::{AtomicU32, Ordering};

    const IRQ: InterruptNumber = 5;

    type CountF = impl InterruptHandlerFn;

    /// A pended, enabled interrupt runs the closure attached to it once,
    /// through the kernel's dispatch.
    #[test_case]
    #[define_opaque(CountF)]
    fn a_pended_interrupt_runs_its_closure() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        static HANDLER: InterruptHandler<{ Priority::interrupt(1) }, CountF> =
            InterruptHandler::new();

        khal::reset();
        let handler = HANDLER.init(IRQ).attach(|| {
            RUNS.fetch_add(1, Ordering::SeqCst);
        });
        handler.enable();
        khal::pend_interrupt(IRQ);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 1);
    }
}
