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
    ConstLocalCell, LocalCell, SharedStorage, SharedStorageProvider, StorageGroupMember,
};
use crate::priority::Priority;
use crate::task::{ExecutorHandle, JoinHandle, TaskHandle};
use core::future::Future;

use core::mem::MaybeUninit;

/// Configures an [`EventHandler`](super::EventHandler) between `init` and
/// `attach`.
#[must_use = "a claimed handler runs nothing until `attach`"]
pub struct EventHandlerBuilder<
    const PRIO: Priority,
    F: EventHandlerFn,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    handler: &'static RawEventHandler,
    closure: &'static mut MaybeUninit<F>,
}

impl<const PRIO: Priority, F: EventHandlerFn, const CORE: CoreId>
    EventHandlerBuilder<PRIO, F, CORE>
{
    pub(crate) fn new(
        handler: &'static RawEventHandler,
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

/// Owner of an attached [`EventHandler`](super::EventHandler).
pub struct EventHandlerHandle<const PRIO: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    handler: &'static RawEventHandler,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerHandle<PRIO, CORE> {
    fn raw(&self) -> &'static RawEventHandler {
        self.handler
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

// SAFETY: the handler runs at `PRIO` on `CORE`; every builder that joins
// its group carries the same parameters.
unsafe impl<const PRIO: Priority, const CORE: CoreId> StorageGroupMember<PRIO, CORE>
    for &EventHandlerHandle<PRIO, CORE>
{
    fn shared_storage(&self) -> SharedStorage<PRIO, CORE> {
        SharedStorage::from_storage(&self.raw().local_storage)
    }
}

#[cfg(all(test, feature = "khal-test"))]
mod tests {
    use super::*;
    use crate::events::EventHandler;
    use crate::khal;
    use crate::local::{ConstLocalCell, LocalCell, LocalStorage, StorageGroup};
    use crate::sync::atomic::{AtomicU32, Ordering};
    use crate::task::{EventHandlerExecutor, TaskPool};
    use core::future::Ready;
    use core::pin::Pin;
    use core::task::{Context, Poll, Waker};

    const PRIO: Priority = Priority::interrupt(1);

    /// A task spawned through a handler's handle runs on the executor
    /// its storage group hosts; a group without an executor refuses the
    /// spawn.
    #[test_case]
    fn a_task_spawned_through_the_handle_runs_on_the_groups_executor() {
        static HANDLER: EventHandler<PRIO, fn()> = EventHandler::new();
        static EXECUTOR: EventHandlerExecutor<PRIO> = EventHandlerExecutor::new();
        static POOL: TaskPool<Ready<u32>, 2> = TaskPool::new();

        let handler = HANDLER.init().attach(|| {});
        let task = POOL.alloc().unwrap().attach(|| core::future::ready(1));
        assert!(handler.spawn(task).is_err());

        // The executor joins the handler's group after the handler is
        // built; the handle finds it through the group.
        let _executor = EXECUTOR
            .init()
            .share_storage_with(&handler)
            .publish()
            .build();
        let task = POOL.alloc().unwrap().attach(|| core::future::ready(7));
        let join = handler.spawn(task).ok().unwrap();

        // The spawn raises the executor's handler; its poll runs the task.
        khal::pump();
        assert!(join.is_finished());
        let mut output = Poll::Pending;
        join.try_read_output(&mut output, Waker::noop());
        assert_eq!(output, Poll::Ready(7));
    }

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

    /// The event handler and executor builders link cells into their
    /// groups; the handler reads both from its context, and a task on
    /// the executor reads both from the executor's.
    #[test_case]
    fn builders_link_cells_into_the_group() {
        static HANDLER: EventHandler<PRIO, fn()> = EventHandler::new();
        static EXECUTOR: EventHandlerExecutor<PRIO> = EventHandlerExecutor::new();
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

        let handler = HANDLER.init().with_const_local(&TAG).attach(|| {
            assert_eq!(LocalStorage::get::<Tag>(), Some(Tag(42)));
            assert_eq!(LocalStorage::get::<Limit>(), Some(Limit(3)));
            record(0);
        });
        let executor = EXECUTOR
            .init()
            .with_local(&LIMIT, || Limit(3))
            .share_storage_with(&handler)
            .build();

        handler.send_events(1);
        khal::pump();
        assert_eq!(seen(0), Some(42));

        let join = executor.spawn(POOL.alloc().unwrap().attach(|| ReadEntries));
        khal::pump();
        let mut output = Poll::Pending;
        join.try_read_output(&mut output, Waker::noop());
        assert_eq!(output, Poll::Ready((Some(Tag(42)), Some(Limit(3)))));
    }

    /// A handler joins a group by a handle or by a group static, and a
    /// group whose root has members joins another: an entry linked
    /// before any join is read by every member afterwards.
    #[test_case]
    fn handlers_joining_by_handle_and_by_group_share_one_namespace() {
        static A: EventHandler<PRIO, fn()> = EventHandler::new();
        static B: EventHandler<PRIO, fn()> = EventHandler::new();
        static C: EventHandler<PRIO, fn()> = EventHandler::new();
        static D: EventHandler<PRIO, fn()> = EventHandler::new();
        static GROUP: StorageGroup<PRIO> = StorageGroup::new();
        static CELL: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(7));

        let a = A.init().with_const_local(&CELL).attach(|| record(0));
        let b = B.init().share_storage_with(&a).attach(|| record(1));
        let c = C.init().share_storage_with(&GROUP).attach(|| record(2));
        // `a` is the root of {a, b}; it joins {c, GROUP} through `d`.
        let _d = D
            .init()
            .share_storage_with(&a)
            .share_storage_with(&c)
            .attach(|| {});

        for handle in [&a, &b, &c] {
            handle.send_events(1);
        }
        khal::pump();
        assert_eq!([seen(0), seen(1), seen(2)], [Some(7); 3]);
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
