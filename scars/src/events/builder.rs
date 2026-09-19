//! Event handler builder and initialization
//!
//! This module provides the builder pattern for configuring and initializing
//! event handlers.

use super::{
    handler::{EventHandler, EventHandlerFn},
    raw::RawEventHandler,
    sender::{EventReceiver, EventSender},
};
use crate::events::Events;
use crate::kernel::hal::CoreId;
use crate::local::{ConstLocalCell, LocalCell, LocalStorage, SharedStorage, SharedStorageProvider};
use crate::priority::Priority;
use crate::task::{ExecutorHandle, JoinHandle, TaskHandle};
use core::future::Future;

use core::mem::MaybeUninit;
use core::ptr::NonNull;

/// Event handler builder for configuration before attachment
pub struct EventHandlerBuilder<
    const PRIO: Priority,
    F: EventHandlerFn,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    handler: &'static mut RawEventHandler,
    closure: &'static mut MaybeUninit<F>,
}

impl<const PRIO: Priority, F: EventHandlerFn, const CORE: CoreId>
    EventHandlerBuilder<PRIO, F, CORE>
{
    pub(crate) fn new(
        handler: &'static mut RawEventHandler,
        closure: &'static mut MaybeUninit<F>,
    ) -> Self {
        Self { handler, closure }
    }

    /// Initialize `cell` with `init` and link it into this handler's
    /// storage group. Panics if the group holds an entry of type `T`.
    pub fn with_local<T: 'static>(
        self,
        cell: &'static LocalCell<T>,
        init: impl FnOnce() -> T,
    ) -> Self {
        self.handler.local_storage.head().put_init_with(cell, init);
        self
    }

    /// Take `cell` and link it into this handler's storage group. Panics
    /// if the group holds an entry of type `T`.
    pub fn with_const_local<T: 'static>(self, cell: &'static ConstLocalCell<T>) -> Self {
        self.handler.local_storage.head().put_take(cell);
        self
    }

    /// Join `provider`'s storage group: the entries of this handler's
    /// group and of `provider`'s merge into one namespace, which every
    /// member of either resolves to from then on. Panics if both groups
    /// hold an entry of the same type. See [`crate::local`].
    pub fn share_storage_with<S: SharedStorageProvider<PRIO, CORE>>(self, provider: S) -> Self {
        self.handler
            .local_storage
            .share_with(provider.shared_storage().storage());
        self
    }

    /// Attach a closure to this event handler
    pub fn attach(self, closure: F) -> EventHandlerHandle<PRIO, CORE> {
        let closure_ref = self.closure.write(closure);
        let closure_ptr = closure_ref as *const F as *mut _;
        // No lock: the builder owns the only reference to the handler
        // until it returns a handle, so nothing can observe these writes
        // part-way. A core-typed lock would also be unusable here, since
        // a handler bound to another core is built on this one.
        unsafe {
            self.handler
                .attach(EventHandler::<PRIO, F, CORE>::closure_wrapper, closure_ptr)
        };

        // SAFETY: self.handler is a valid &'static mut from StaticCell
        EventHandlerHandle {
            handler: NonNull::from(self.handler),
        }
    }

    /// Get the base priority
    pub fn base_priority(&self) -> Priority {
        self.handler.priority()
    }

    /// `LocalStorage` slot for this event handler.
    pub fn local_storage(&self) -> &'static LocalStorage {
        // SAFETY: handler is reachable for 'static.
        let h: &'static RawEventHandler = unsafe { &*(self.handler as *const RawEventHandler) };
        h.local_storage()
    }
}

/// Initialized event handler after it has been built
///
/// Uniquely owned reference to an event handler
pub struct EventHandlerHandle<const PRIO: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    handler: NonNull<RawEventHandler>,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerHandle<PRIO, CORE> {
    /// Get a static reference to the raw event handler
    ///
    /// # Safety
    /// The NonNull pointer is guaranteed to be valid for 'static lifetime
    /// as it was created from a StaticCell.
    fn raw(&self) -> &'static RawEventHandler {
        // SAFETY: self.handler points to data in a StaticCell with 'static lifetime
        unsafe { self.handler.as_ref() }
    }

    /// Spawn a task onto the executor published in this handler's
    /// storage group. Any context; the future moves to the handler's
    /// context. `Err` when the group holds no executor.
    ///
    /// The lookup takes no borrow and is unsynchronized against the
    /// group's handlers linking or unlinking entries; the group's entries
    /// are linked in `init`.
    pub fn spawn<F: Future + Send>(
        &self,
        task: TaskHandle<F>,
    ) -> Result<JoinHandle<F::Output>, ()> {
        let executor = self
            .raw()
            .local_storage()
            .head()
            .as_ptr::<ExecutorHandle>()
            .ok_or(())?;
        // SAFETY: the pointer is into a 'static cell. The handle is copied
        // out and no reference outlives the read; the codebase never
        // writes a published `ExecutorHandle`, so the read aliases no
        // `&mut`.
        let executor: ExecutorHandle = unsafe { executor.read() };
        Ok(executor.spawn(task))
    }

    /// `LocalStorage` slot for this event handler.
    pub fn local_storage(&self) -> &'static LocalStorage {
        self.raw().local_storage()
    }

    /// Get the base priority
    pub fn priority(&self) -> Priority {
        self.raw().priority()
    }

    /// Send events to this handler.
    pub fn send_events(&self, events: Events) {
        self.raw().send_events(events);
    }

    /// Get a cheap, copyable sender for this handler.
    pub fn sender(&self) -> EventSender {
        self.raw().sender()
    }
}

unsafe impl<const PRIO: Priority, const CORE: CoreId> Send for EventHandlerHandle<PRIO, CORE> {}
unsafe impl<const PRIO: Priority, const CORE: CoreId> Sync for EventHandlerHandle<PRIO, CORE> {}

impl<const PRIO: Priority, const CORE: CoreId> SharedStorageProvider<PRIO, CORE>
    for &EventHandlerHandle<PRIO, CORE>
{
    fn shared_storage(&self) -> SharedStorage<PRIO, CORE> {
        // SAFETY: the handler runs at `PRIO` on `CORE`; every builder
        // that joins its group carries the same parameters.
        unsafe { SharedStorage::from_storage(&self.raw().local_storage) }
    }
}

#[cfg(all(test, feature = "khal-test"))]
mod tests {
    use super::*;
    use crate::events::EventHandler;
    use crate::local::{ConstLocalCell, LocalCell, StorageGroup};
    use crate::task::EventHandlerExecutor;

    const PRIO: Priority = Priority::interrupt(1);

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct Shared(u32);

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct Tag(u32);
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct Limit(u32);

    /// The event handler and executor builders link cells into their
    /// groups.
    #[test_case]
    fn builders_link_cells_into_the_group() {
        static HANDLER: EventHandler<PRIO, fn()> = EventHandler::new();
        static EXECUTOR: EventHandlerExecutor<PRIO> = EventHandlerExecutor::new();
        static TAG: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(42));
        static LIMIT: LocalCell<Limit> = LocalCell::new();

        let handler = HANDLER.init().with_const_local(&TAG).attach(|| {});
        let executor = EXECUTOR
            .init()
            .with_local(&LIMIT, || Limit(3))
            .share_storage_with(&handler)
            .build();

        for storage in [handler.local_storage(), executor.local_storage()] {
            assert_eq!(storage.head().get::<Tag>(), Some(Tag(42)));
            assert_eq!(storage.head().get::<Limit>(), Some(Limit(3)));
        }
    }

    /// A handler joins a group by a handle or by a group static, and a
    /// group whose root has members joins another: an entry linked
    /// before any join is reachable from every member afterwards.
    #[test_case]
    fn handlers_joining_by_handle_and_by_group_share_one_namespace() {
        static A: EventHandler<PRIO, fn()> = EventHandler::new();
        static B: EventHandler<PRIO, fn()> = EventHandler::new();
        static C: EventHandler<PRIO, fn()> = EventHandler::new();
        static GROUP: StorageGroup<PRIO> = StorageGroup::new();
        static CELL: ConstLocalCell<Shared> = ConstLocalCell::new(Shared(7));

        let a = A.init().with_const_local(&CELL).attach(|| {});
        let b = B.init().share_storage_with(&a).attach(|| {});
        let c = C.init().share_storage_with(&GROUP).attach(|| {});
        // `a` is the root of {a, b}; it joins {c, GROUP}.
        a.local_storage()
            .share_with((&c).shared_storage().storage());

        let group_head = (&GROUP).shared_storage().storage().head();
        for handle in [&a, &b, &c] {
            assert!(core::ptr::eq(handle.local_storage().head(), group_head));
            assert_eq!(
                handle.local_storage().head().get::<Shared>(),
                Some(Shared(7))
            );
        }
    }
}
