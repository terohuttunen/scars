//! Interrupt builder and initialization
//!
//! This module provides the builder pattern for configuring and initializing
//! interrupt handlers

use super::{InterruptHandler, InterruptHandlerFn, InterruptNumber, RawInterruptHandler};
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::hal::CoreId;
use crate::local::{
    ConstLocalCell, Joined, Linked, LocalCell, OwnStorage, SharedStorage, Unlinked,
};
use crate::priority::Priority;
use crate::sync::lock::interrupt_lock::InterruptLock;
use crate::task::EventHandlerExecutorHandle;

use core::marker::PhantomData;
use core::mem::MaybeUninit;

/// Configures an [`InterruptHandler`] between `init` and `attach`. `S`
/// is the storage state: the builder links cells into the handler's
/// storage or joins a storage group, never both.
#[must_use = "a claimed handler runs nothing until `attach`"]
pub struct InterruptBuilder<
    const PRIO: Priority,
    F: InterruptHandlerFn,
    const CORE: CoreId = { CoreId::DEFAULT },
    S = Unlinked,
> {
    handler: &'static RawInterruptHandler,
    closure: &'static mut MaybeUninit<F>,
    _storage: PhantomData<S>,
}

impl<const PRIO: Priority, F: InterruptHandlerFn, const CORE: CoreId>
    InterruptBuilder<PRIO, F, CORE>
{
    pub(crate) fn new(
        handler: &'static RawInterruptHandler,
        closure: &'static mut MaybeUninit<F>,
    ) -> Self {
        Self {
            handler,
            closure,
            _storage: PhantomData,
        }
    }

    /// Join `group`: the handler resolves every entry through the
    /// group's list. See [`crate::local`].
    pub fn share_storage_with(
        self,
        group: SharedStorage<PRIO, CORE>,
    ) -> InterruptBuilder<PRIO, F, CORE, Joined> {
        self.handler.local_storage.join(group.storage());
        self.into_state()
    }
}

impl<const PRIO: Priority, F: InterruptHandlerFn, const CORE: CoreId, S: OwnStorage>
    InterruptBuilder<PRIO, F, CORE, S>
{
    /// Initialize `cell` with `init` and link it into this handler's
    /// storage. Raises `RuntimeError::LocalStorageDuplicate` if the storage
    /// holds an entry of type `T`. `init` runs in the calling context and
    /// its value moves to the handler's.
    pub fn with_local<T: Send + 'static>(
        self,
        cell: &'static LocalCell<T>,
        init: impl FnOnce() -> T,
    ) -> InterruptBuilder<PRIO, F, CORE, Linked> {
        self.handler.local_storage.head().put_init_with(cell, init);
        self.into_state()
    }

    /// Take `cell` and link it into this handler's storage. Raises
    /// `RuntimeError::LocalStorageDuplicate` if the storage holds an entry
    /// of type `T`.
    pub fn with_const_local<T: 'static>(
        self,
        cell: &'static ConstLocalCell<T>,
    ) -> InterruptBuilder<PRIO, F, CORE, Linked> {
        self.handler.local_storage.head().put_take(cell);
        self.into_state()
    }
}

impl<const PRIO: Priority, F: InterruptHandlerFn, const CORE: CoreId, S>
    InterruptBuilder<PRIO, F, CORE, S>
{
    /// The builder in storage state `T`.
    fn into_state<T>(self) -> InterruptBuilder<PRIO, F, CORE, T> {
        InterruptBuilder {
            handler: self.handler,
            closure: self.closure,
            _storage: PhantomData,
        }
    }

    /// Make `executor` the one that
    /// [`LocalExecutor`](crate::local::LocalExecutor) resolves in the
    /// handler's context. `executor` runs at `PRIO` on `CORE`, so it never
    /// interleaves with the handler.
    pub fn with_executor(self, executor: &EventHandlerExecutorHandle<PRIO, CORE>) -> Self {
        // SAFETY: the executor runs at `PRIO` on `CORE`, the handler's, and
        // the handler has not run: `attach` sets its vector.
        unsafe { self.handler.set_executor(executor.handle()) };
        self
    }

    /// Attach a closure to this interrupt handler: write it into the
    /// storage the handler's context points at, then set the interrupt's
    /// vector and priority. The interrupt stays disabled until
    /// [`InterruptHandlerHandle::enable`]. Thread context and `init`
    /// only: raises `NotInThread` from an interrupt or event
    /// handler. Raises `InterruptReserved` if the interrupt is one the khal
    /// dispatches to the kernel itself, and `InterruptAlreadyAttached` if
    /// another handler is attached to the interrupt on `CORE`.
    pub fn attach(self, closure: F) -> InterruptHandlerHandle<PRIO, CORE> {
        self.closure.write(closure);
        // SAFETY: `closure_wrapper` is the wrapper for `F`, and the
        // handler is `'static`.
        InterruptLock::<CORE>::with(|key| unsafe {
            self.handler.attach(
                InterruptHandler::<PRIO, F, CORE>::closure_wrapper as *const (),
                key,
            )
        });
        InterruptHandlerHandle {
            handler: self.handler,
        }
    }

    /// Get the interrupt number
    pub fn interrupt_number(&self) -> InterruptNumber {
        self.handler.interrupt_number()
    }

    /// Get the base priority
    pub fn base_priority(&self) -> Priority {
        self.handler.base_priority()
    }
}

/// `InterruptBuilder::with_local` does not link a value that is not
/// `Send`.
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use core::marker::PhantomData;
/// use scars::Priority;
/// use scars::interrupt::InterruptBuilder;
/// use scars::local::LocalCell;
///
/// struct Token(PhantomData<*const ()>);
///
/// static TOKEN: LocalCell<Token> = LocalCell::new();
///
/// fn link(builder: InterruptBuilder<{ Priority::interrupt(1) }, fn()>) {
///     let _ = builder.with_local(&TOKEN, || Token(PhantomData));
/// }
/// ```
#[cfg(doctest)]
struct WithLocalTakesSend;

/// `InterruptBuilder` links cells into its own storage or joins a storage
/// group, never both.
///
/// ```compile_fail,E0599
/// #![no_std]
///
/// use scars::local::{ConstLocalCell, SharedStorage};
/// use scars::interrupt::InterruptBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: InterruptBuilder<{ Priority::interrupt(1) }, fn()>,
///     group: SharedStorage<{ Priority::interrupt(1) }, { CoreId::DEFAULT }>,
/// ) {
///     let _ = builder.with_const_local(&CELL).share_storage_with(group);
/// }
/// ```
///
/// ```compile_fail,E0599
/// #![no_std]
///
/// use scars::local::{ConstLocalCell, SharedStorage};
/// use scars::interrupt::InterruptBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: InterruptBuilder<{ Priority::interrupt(1) }, fn()>,
///     group: SharedStorage<{ Priority::interrupt(1) }, { CoreId::DEFAULT }>,
/// ) {
///     let _ = builder.share_storage_with(group).with_const_local(&CELL);
/// }
/// ```
#[cfg(doctest)]
struct LinksOrJoins;

/// Owner of an attached [`InterruptHandler`].
pub struct InterruptHandlerHandle<const PRIO: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    handler: &'static RawInterruptHandler,
}

impl<const PRIO: Priority, const CORE: CoreId> InterruptHandlerHandle<PRIO, CORE> {
    fn raw(&self) -> &'static RawInterruptHandler {
        self.handler
    }

    /// Enable the interrupt at the hardware level.
    pub fn enable(&self) {
        let handler = self.raw();
        InterruptLock::<CORE>::with(|key| {
            if !handler.is_attached(key.erase()) {
                kernel_panic(&KernelPanic::HandlerNotAttached {
                    number: handler.interrupt_number(),
                });
            }
            handler.enable_interrupt(key.erase());
        })
    }

    /// Disable the interrupt at the hardware level.
    pub fn disable(&self) {
        let handler = self.raw();
        InterruptLock::<CORE>::with(|key| {
            handler.disable_interrupt(key.erase());
        })
    }

    /// Type-erased reference to the handler. The ref reads its core from
    /// the handler, which matches `CORE`.
    pub fn get_ref(&self) -> super::InterruptRef {
        super::InterruptRef::new(self.raw())
    }

    /// Get the interrupt number
    pub fn interrupt_number(&self) -> InterruptNumber {
        self.raw().interrupt_number()
    }

    /// Get the base priority
    pub fn base_priority(&self) -> Priority {
        self.raw().base_priority()
    }
}
