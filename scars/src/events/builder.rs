//! Event handler builder and initialization
//!
//! This module provides the builder pattern for configuring and initializing
//! event handlers.

use super::{
    handler::EventHandlerFn,
    raw::RawEventHandler,
    reference::EventHandlerRef,
    sender::{EventReceiver, EventSender},
};
use crate::events::Events;
use crate::kernel::hal::CoreId;
use crate::local::{
    ConstLocalCell, Joined, Linked, LocalCell, OwnStorage, SharedStorage, Unlinked,
};
use crate::priority::Priority;
use crate::task::EventHandlerExecutorHandle;

use core::marker::PhantomData;
use core::mem::MaybeUninit;

/// Configures an [`EventHandler`](super::EventHandler) between `init` and
/// `attach`. `S` is the storage state: the builder links cells into the
/// handler's storage or joins a storage group, never both.
#[must_use = "a claimed handler runs nothing until `attach`"]
pub struct EventHandlerBuilder<
    const PRIO: Priority,
    F: EventHandlerFn,
    const CORE: CoreId = { CoreId::DEFAULT },
    S = Unlinked,
> {
    handler: &'static RawEventHandler,
    closure: &'static mut MaybeUninit<F>,
    _storage: PhantomData<S>,
}

impl<const PRIO: Priority, F: EventHandlerFn, const CORE: CoreId>
    EventHandlerBuilder<PRIO, F, CORE>
{
    pub(crate) fn new(
        handler: &'static RawEventHandler,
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
    ) -> EventHandlerBuilder<PRIO, F, CORE, Joined> {
        self.handler.local_storage.join(group.storage());
        self.into_state()
    }
}

impl<const PRIO: Priority, F: EventHandlerFn, const CORE: CoreId, S: OwnStorage>
    EventHandlerBuilder<PRIO, F, CORE, S>
{
    /// Initialize `cell` with `init` and link it into this handler's
    /// storage. Raises `RuntimeError::LocalStorageDuplicate` if the storage
    /// holds an entry of type `T`. `init` runs in the calling context and
    /// its value moves to the handler's.
    pub fn with_local<T: Send + 'static>(
        self,
        cell: &'static LocalCell<T>,
        init: impl FnOnce() -> T,
    ) -> EventHandlerBuilder<PRIO, F, CORE, Linked> {
        self.handler.local_storage.head().put_init_with(cell, init);
        self.into_state()
    }

    /// Take `cell` and link it into this handler's storage. Raises
    /// `RuntimeError::LocalStorageDuplicate` if the storage holds an entry
    /// of type `T`.
    pub fn with_const_local<T: 'static>(
        self,
        cell: &'static ConstLocalCell<T>,
    ) -> EventHandlerBuilder<PRIO, F, CORE, Linked> {
        self.handler.local_storage.head().put_take(cell);
        self.into_state()
    }
}

impl<const PRIO: Priority, F: EventHandlerFn, const CORE: CoreId, S>
    EventHandlerBuilder<PRIO, F, CORE, S>
{
    /// The builder in storage state `T`.
    fn into_state<T>(self) -> EventHandlerBuilder<PRIO, F, CORE, T> {
        EventHandlerBuilder {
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
        // the handler has not run: no sender exists before `attach`.
        unsafe { self.handler.set_executor(executor.handle()) };
        self
    }

    /// Attach a closure to this event handler. The closure is written
    /// into the storage the handler's argument points at; no sender
    /// exists before this returns, so nothing can raise the handler
    /// part-way through the write.
    pub fn attach(self, closure: F) -> EventHandlerHandle<PRIO, CORE> {
        self.closure.write(closure);
        EventHandlerHandle {
            handler: self.handler,
        }
    }

    /// Get the base priority
    pub fn base_priority(&self) -> Priority {
        self.handler.priority()
    }
}

/// `EventHandlerBuilder::with_local` does not link a value that is not
/// `Send`.
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use core::marker::PhantomData;
/// use scars::Priority;
/// use scars::events::EventHandlerBuilder;
/// use scars::local::LocalCell;
///
/// struct Token(PhantomData<*const ()>);
///
/// static TOKEN: LocalCell<Token> = LocalCell::new();
///
/// fn link(builder: EventHandlerBuilder<{ Priority::interrupt(1) }, fn()>) {
///     let _ = builder.with_local(&TOKEN, || Token(PhantomData));
/// }
/// ```
#[cfg(doctest)]
struct WithLocalTakesSend;

/// `EventHandlerBuilder` links cells into its own storage or joins a storage
/// group, never both.
///
/// ```compile_fail,E0599
/// #![no_std]
///
/// use scars::local::{ConstLocalCell, SharedStorage};
/// use scars::events::EventHandlerBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: EventHandlerBuilder<{ Priority::interrupt(1) }, fn()>,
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
/// use scars::events::EventHandlerBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: EventHandlerBuilder<{ Priority::interrupt(1) }, fn()>,
///     group: SharedStorage<{ Priority::interrupt(1) }, { CoreId::DEFAULT }>,
/// ) {
///     let _ = builder.share_storage_with(group).with_const_local(&CELL);
/// }
/// ```
#[cfg(doctest)]
struct LinksOrJoins;

/// Owner of an attached [`EventHandler`](super::EventHandler).
pub struct EventHandlerHandle<const PRIO: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    handler: &'static RawEventHandler,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerHandle<PRIO, CORE> {
    fn raw(&self) -> &'static RawEventHandler {
        self.handler
    }

    /// Get the base priority
    pub fn base_priority(&self) -> Priority {
        self.raw().priority()
    }

    /// Type-erased reference to the handler.
    pub fn get_ref(&self) -> EventHandlerRef {
        EventHandlerRef::new(self.raw())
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

#[cfg(all(test, feature = "khal-test"))]
mod tests {
    use super::*;
    use crate::events::EventHandler;
    use crate::khal;
    use crate::local::{ConstLocalCell, LocalCell, LocalExecutor, LocalStorage, StorageGroup};
    use crate::sync::atomic::{AtomicU32, Ordering};
    use crate::task::{EventHandlerExecutor, TaskPool};
    use core::future::Future;
    use core::pin::Pin;
    use core::task::{Context, Poll, Waker};

    const PRIO: Priority = Priority::interrupt(1);

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct Tag(u32);
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct Limit(u32);

    /// What a handler's closure read from its own namespace, keyed by
    /// the handler: the group's entries are reached from inside the
    /// context alone. On the mock khal a raised handler runs inside
    /// `khal::pump`.
    static SEEN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
    const NONE: u32 = u32::MAX;

    fn record(index: usize) {
        let value = LocalStorage::get::<Tag>().map_or(NONE, |tag| tag.0);
        SEEN[index].store(value, Ordering::Relaxed);
    }

    fn seen(index: usize) -> Option<u32> {
        match SEEN[index].load(Ordering::Relaxed) {
            NONE => None,
            value => Some(value),
        }
    }

    /// The group's builder links cells; an executor and a handler join
    /// the group, and the handler names the executor with
    /// `with_executor`. The handler reads the cells and resolves the
    /// executor, and a task on the executor reads the cells from the
    /// executor's context.
    #[test_case]
    fn members_of_a_group_read_its_cells() {
        static HANDLER: EventHandler<PRIO, fn()> = EventHandler::new();
        static EXECUTOR: EventHandlerExecutor<PRIO> = EventHandlerExecutor::new();
        static GROUP: StorageGroup<PRIO> = StorageGroup::new();
        static TAG: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(42));
        static LIMIT: LocalCell<Limit> = LocalCell::new();
        static POOL: TaskPool<ReadEntries, 1> = TaskPool::new();

        /// Reads the entries from the polling context.
        struct ReadEntries;
        impl Future for ReadEntries {
            type Output = (Option<Tag>, Option<Limit>);
            fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
                Poll::Ready((LocalStorage::get::<Tag>(), LocalStorage::get::<Limit>()))
            }
        }

        let group = GROUP
            .init()
            .with_const_local(&TAG)
            .with_local(&LIMIT, || Limit(3))
            .build();
        let executor = EXECUTOR.init().share_storage_with(group).build();
        let handler = HANDLER
            .init()
            .share_storage_with(group)
            .with_executor(&executor)
            .attach(|| {
                assert_eq!(LocalStorage::get::<Tag>(), Some(Tag(42)));
                assert_eq!(LocalStorage::get::<Limit>(), Some(Limit(3)));
                assert!(LocalExecutor::is_available());
                record(0);
            });

        handler.send_events(1);
        khal::pump();
        assert_eq!(seen(0), Some(42));

        let join = executor.spawn(POOL.alloc().unwrap().attach(|| ReadEntries));
        khal::pump();
        let mut output = Poll::Pending;
        join.try_read_output(&mut output, Waker::noop());
        assert_eq!(output, Poll::Ready((Some(Tag(42)), Some(Limit(3)))));
    }

    /// Handlers that joined a group read its entries; a handler that
    /// joined none reads the cells its own builder linked.
    #[test_case]
    fn joined_handlers_read_the_group_and_others_their_own() {
        static A: EventHandler<PRIO, fn()> = EventHandler::new();
        static B: EventHandler<PRIO, fn()> = EventHandler::new();
        static C: EventHandler<PRIO, fn()> = EventHandler::new();
        static GROUP: StorageGroup<PRIO> = StorageGroup::new();
        static SHARED: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(7));
        static OWN: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(9));

        let group = GROUP.init().with_const_local(&SHARED).build();
        let a = A.init().share_storage_with(group).attach(|| record(0));
        let b = B.init().share_storage_with(group).attach(|| record(1));
        let c = C.init().with_const_local(&OWN).attach(|| record(2));

        for handle in [&a, &b, &c] {
            handle.send_events(1);
        }
        khal::pump();
        assert_eq!([seen(0), seen(1), seen(2)], [Some(7), Some(7), Some(9)]);
    }
}

#[cfg(test)]
mod send_tests {
    use super::*;
    use crate::interrupt::InterruptHandlerHandle;
    use crate::task::EventHandlerExecutorHandle;
    use crate::thread::ThreadHandle;

    const PRIO: Priority = Priority::interrupt(1);

    /// The handles hold `'static` references to `Sync` kernel objects,
    /// so they move and share between contexts.
    #[test_case]
    fn handles_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<EventHandlerHandle<PRIO>>();
        assert_send_sync::<InterruptHandlerHandle<PRIO>>();
        assert_send_sync::<EventHandlerExecutorHandle<PRIO>>();
        assert_send_sync::<ThreadHandle>();
    }
}
