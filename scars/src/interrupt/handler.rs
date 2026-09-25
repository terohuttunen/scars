use super::{InterruptBuilder, InterruptNumber, RawInterruptHandler};

use crate::kernel::hal::CoreId;
use crate::priority::Priority;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use static_cell::ConstStaticCell;

pub trait InterruptHandlerFn: FnMut() + Send + 'static {}

impl<F: FnMut() + Send + 'static> InterruptHandlerFn for F {}

/// Static interrupt handler container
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
    /// `PRIO` must be an interrupt priority up to
    /// `MAX_INTERRUPT_PRIORITY`; asserted at compile time.
    pub const fn new() -> InterruptHandler<PRIO, F, CORE> {
        assert!(
            PRIO.is_interrupt(),
            "Interrupt handler priority must be an interrupt priority"
        );
        assert!(
            PRIO.is_supported(),
            "Interrupt handler priority must be at most MAX_INTERRUPT_PRIORITY"
        );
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

    /// C-style wrapper function for the interrupt closure
    pub(crate) unsafe extern "C" fn closure_wrapper(context_ptr: *mut ::core::ffi::c_void) {
        let context = unsafe { &*(context_ptr as *const RawInterruptHandler) };
        let closure = unsafe { &mut *(context.closure_ptr() as *mut F) };

        // Call closure
        closure();
    }
}

unsafe impl<const PRIO: Priority, F: InterruptHandlerFn, const CORE: CoreId> Sync
    for InterruptHandler<PRIO, F, CORE>
{
}
