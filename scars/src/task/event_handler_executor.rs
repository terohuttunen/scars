//! Executor polled from an event handler.
//!
//! An [`EventHandlerExecutor`] runs its poll cycle in a software interrupt
//! at an interrupt priority, on one core. Spawns and wakes from any context
//! raise the handler with `EXECUTOR_WAKEUP_EVENT`; sleep deadlines arm an
//! [`EventTimer`] that sends the same event. Tasks on it may wait for
//! events through [`WaitForEvents`](crate::task::WaitForEvents), and may
//! not block.

use super::JoinHandle;
use super::executor::{Executor, ExecutorHandle, RawExecutor};
use super::raw_task::{RawTask, TaskHandle};
use crate::Priority;
use crate::events::{EXECUTOR_WAKEUP_EVENT, Events, raw::RawEventHandler, sender::EventReceiver};
use crate::kernel::hal::CoreId;
use crate::kernel::scheduler::EventTimer;
use crate::local::{
    ConstLocalCell, LocalCell, LocalStorage, Publish, PublishCtx, PublishError, SharedStorage,
    SharedStorageProvider,
};
use core::future::Future;
use core::pin::Pin;
use core::ptr::NonNull;
use static_cell::StaticCell;

pub struct RawEventHandlerExecutor {
    /// The queues. The ready, sleep and finished lists are the handler's
    /// alone.
    raw: RawExecutor,
    /// The software interrupt the poll cycle runs in. Its pending events
    /// are the executor's event source.
    event_handler: RawEventHandler,
    /// Armed by the handler for the earliest sleep deadline; sends
    /// `EXECUTOR_WAKEUP_EVENT` to `event_handler`.
    event_timer: EventTimer,
    /// Cell used by [`Publish`] to install this executor's handle into
    /// the active local-storage namespace.
    handle_cell: LocalCell<ExecutorHandle>,
}

impl RawEventHandlerExecutor {
    pub const fn new(priority: Priority, core: CoreId) -> Self {
        Self {
            raw: RawExecutor::new(),
            event_handler: RawEventHandler::new(priority, core),
            event_timer: EventTimer::new(),
            handle_cell: LocalCell::new(),
        }
    }

    /// Spawn a task onto this executor. Any context; the future moves to
    /// the handler's context.
    pub fn spawn<F: Future + Send>(
        &'static self,
        task_handle: TaskHandle<F>,
    ) -> JoinHandle<F::Output> {
        self.handle().spawn(task_handle)
    }

    /// The interrupt priority the poll cycle runs at.
    pub fn priority(&self) -> Priority {
        self.event_handler.priority()
    }

    /// Local storage of the executor's event handler.
    pub fn local_storage(&self) -> &LocalStorage {
        self.event_handler.local_storage()
    }

    /// Install the handler function. The kernel calls `handler_fn(arg_ptr)`
    /// from the handler's interrupt context whenever events reach it.
    ///
    /// # Safety
    /// `arg_ptr` must point at the value `handler_fn` casts it to, valid
    /// for `'static`, and that value must be sound to access from the
    /// handler's interrupt context concurrently with every other context
    /// that reaches it.
    pub unsafe fn attach(&mut self, handler_fn: fn(*mut ()), arg_ptr: *mut ()) {
        // SAFETY: both are stored unchanged, and `RawEventHandler::execute`
        // passes `arg_ptr` to `handler_fn` alone, which the caller's
        // guarantee covers.
        unsafe { self.event_handler.attach(handler_fn, arg_ptr) };
    }

    /// Send `events` to the executor's tasks. Any context.
    pub fn send_events(&'static self, events: Events) {
        self.event_handler.send_events(events);
    }

    /// The event handler the poll cycle runs in.
    pub fn event_handler(&'static self) -> &'static RawEventHandler {
        &self.event_handler
    }

    /// Handler body: a poll cycle, and the timer armed for the earliest
    /// sleep deadline it reports, or cancelled when it reports none.
    fn executor_poll_handler(raw_ptr: *mut ()) {
        // SAFETY: `raw_ptr` is the `&'static RawEventHandlerExecutor` that
        // `build` attached.
        let raw = unsafe { &*(raw_ptr as *const RawEventHandlerExecutor) };
        let poll_result = raw.raw.poll();

        // SAFETY: the executor is in a `StaticCell` and never moves.
        let timer: Pin<&'static EventTimer> = unsafe { Pin::new_unchecked(&raw.event_timer) };
        match poll_result.deadline_opt {
            Some(deadline) => {
                timer.arm(deadline, raw.event_handler.sender(), EXECUTOR_WAKEUP_EVENT)
            }
            None => timer.cancel(),
        }
    }
}

impl Executor for RawEventHandlerExecutor {
    const SUPPORTS_EVENTS: bool = true;

    fn raw(&'static self) -> *const RawExecutor {
        &self.raw
    }
    fn notify(&'static self) {
        self.event_handler.send_events(EXECUTOR_WAKEUP_EVENT);
    }
    fn priority(&self) -> Priority {
        self.event_handler.priority()
    }
    fn is_driven_by_current_thread(&'static self) -> bool {
        // Polled by the core's service call, never by a thread.
        false
    }
    fn send_events(&'static self, events: Events) {
        self.event_handler.send_events(events);
    }
    fn peek_events(&'static self) -> Events {
        self.event_handler.peek_pending_events()
    }
    fn consume_events(&'static self, mask: Events) -> Events {
        self.event_handler.consume_events(mask)
    }
    fn consume_all_events(&'static self, mask: Events) -> bool {
        self.event_handler.consume_all_events(mask)
    }
    fn resume_task(&'static self, task: Pin<&RawTask>) {
        self.raw.resume_task(task);
    }
}

impl Publish for RawEventHandlerExecutor {
    fn try_publish_to(&'static self, ctx: &mut PublishCtx<'_>) -> Result<(), PublishError> {
        ctx.put_init(&self.handle_cell, |_| self.handle())?;
        Ok(())
    }
}

/// Executor polled from an event handler at interrupt priority `PRIO` on
/// core `CORE`. `PRIO` must be an interrupt priority; asserted by `new`.
pub struct EventHandlerExecutor<const PRIO: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    raw: StaticCell<RawEventHandlerExecutor>,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerExecutor<PRIO, CORE> {
    pub const fn new() -> EventHandlerExecutor<PRIO, CORE> {
        assert!(
            PRIO.is_interrupt(),
            "Event handler executor priority must be an interrupt priority"
        );
        EventHandlerExecutor {
            raw: StaticCell::new(),
        }
    }

    /// Initialize the executor and return its builder. Panics on a second
    /// call.
    pub fn init(&'static self) -> EventHandlerExecutorBuilder<PRIO, CORE> {
        let raw = self
            .raw
            .init_with(|| RawEventHandlerExecutor::new(PRIO, CORE));
        EventHandlerExecutorBuilder::new(raw)
    }
}

// SAFETY: `init` runs once. After `build`, the executor is mutated only
// from its handler on `CORE`, apart from the atomic pending-ready queue and
// the event word.
unsafe impl<const PRIO: Priority, const CORE: CoreId> Sync for EventHandlerExecutor<PRIO, CORE> {}

/// Configures an [`EventHandlerExecutor`] between `init` and `build`.
pub struct EventHandlerExecutorBuilder<
    const PRIO: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    raw: &'static mut RawEventHandlerExecutor,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerExecutorBuilder<PRIO, CORE> {
    pub(crate) fn new(raw: &'static mut RawEventHandlerExecutor) -> Self {
        Self { raw }
    }

    /// Publish the executor's handle into the active local-storage
    /// namespace, where same-priority handlers find it through
    /// [`LocalExecutor::get`](crate::local::LocalExecutor::get).
    ///
    /// When the executor joins a group through
    /// [`with_shared_storage`](Self::with_shared_storage), that call must
    /// come first: a handle published into the executor's own storage is
    /// unreachable once the storage is redirected.
    pub fn publish(self) -> Self {
        // SAFETY: `self.raw` is the `&'static mut` from
        // `StaticCell::init_with`. The shared reference installs a copy of
        // the handle and links `handle_cell` into the storage; the
        // builder's own writes go to `event_handler`.
        let raw_static: &'static RawEventHandlerExecutor =
            unsafe { &*(self.raw as *const RawEventHandlerExecutor) };
        raw_static.local_storage().head().publish(raw_static);
        self
    }

    /// Initialize `cell` with `init` and link it into the executor's
    /// storage. Panics if the storage holds an entry of type `T`.
    pub fn with_local<T: 'static>(
        self,
        cell: &'static LocalCell<T>,
        init: impl FnOnce() -> T,
    ) -> Self {
        self.raw
            .event_handler
            .local_storage
            .head()
            .put_init_with(cell, init);
        self
    }

    /// Take `cell` and link it into the executor's storage. Panics if
    /// the storage holds an entry of type `T`.
    pub fn with_const_local<T: 'static>(self, cell: &'static ConstLocalCell<T>) -> Self {
        self.raw.event_handler.local_storage.head().put_take(cell);
        self
    }

    /// Redirect the executor's local storage to `provider`'s shared
    /// storage.
    pub fn set_shared_storage<S: SharedStorageProvider<PRIO, CORE>>(self, provider: &S) {
        let head = provider.shared_storage().head();
        self.raw.event_handler.local_storage.share_with(head);
    }

    /// [`set_shared_storage`](Self::set_shared_storage), returning the
    /// builder.
    pub fn with_shared_storage<S: SharedStorageProvider<PRIO, CORE>>(self, provider: &S) -> Self {
        let head = provider.shared_storage().head();
        self.raw.event_handler.local_storage.share_with(head);
        self
    }

    /// Attach the poll handler and return the executor's handle.
    pub fn build(self) -> EventHandlerExecutorHandle<PRIO, CORE> {
        let raw_ptr = self.raw as *const RawEventHandlerExecutor as *mut ();
        // SAFETY: `raw_ptr` is `self.raw`, a `'static
        // RawEventHandlerExecutor`, and `executor_poll_handler` casts it
        // back to that type. The handler reaches the queues, which are its
        // context's alone, and the event handler and timer, which are
        // synchronized for any context.
        unsafe {
            self.raw
                .attach(RawEventHandlerExecutor::executor_poll_handler, raw_ptr)
        };

        EventHandlerExecutorHandle {
            raw: NonNull::from(self.raw),
        }
    }

    /// Run `f` on the raw executor.
    pub fn modify<R>(&mut self, f: impl FnOnce(&mut RawEventHandlerExecutor) -> R) -> R {
        f(self.raw)
    }

    /// The interrupt priority the poll cycle runs at.
    pub fn priority(&self) -> Priority {
        self.raw.priority()
    }

    /// Local storage of the executor's event handler.
    pub fn local_storage(&self) -> &LocalStorage {
        self.raw.local_storage()
    }
}

/// Owner of an initialized [`EventHandlerExecutor`].
pub struct EventHandlerExecutorHandle<
    const PRIO: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    raw: NonNull<RawEventHandlerExecutor>,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerExecutorHandle<PRIO, CORE> {
    fn raw(&self) -> &'static RawEventHandlerExecutor {
        // SAFETY: `raw` is the `&'static mut` from `StaticCell::init_with`,
        // taken by `build`; the target never moves.
        unsafe { self.raw.as_ref() }
    }

    fn raw_mut(&mut self) -> &'static mut RawEventHandlerExecutor {
        // SAFETY: as in `raw`; `&mut self` makes this handle's access
        // exclusive.
        unsafe { self.raw.as_mut() }
    }

    /// Spawn a task onto this executor. Any context; the future moves to
    /// the handler's context.
    pub fn spawn<F: Future + Send>(&self, task_handle: TaskHandle<F>) -> JoinHandle<F::Output> {
        self.raw().spawn(task_handle)
    }

    /// Erased handle to the executor.
    pub fn handle(&self) -> ExecutorHandle {
        self.raw().handle()
    }

    /// Run `f` on the raw executor.
    pub fn modify<R>(&mut self, f: impl FnOnce(&mut RawEventHandlerExecutor) -> R) -> R {
        f(self.raw_mut())
    }

    /// Local storage of the executor's event handler.
    pub fn local_storage(&self) -> &'static LocalStorage {
        self.raw().local_storage()
    }

    /// The interrupt priority the poll cycle runs at.
    pub fn priority(&self) -> Priority {
        self.raw().priority()
    }

    /// Send `events` to the executor's tasks. Any context. Tasks take them
    /// through [`WaitForEvents`](crate::task::WaitForEvents).
    pub fn send_events(&self, events: Events) {
        self.raw().send_events(events);
    }

    /// The event handler the poll cycle runs in.
    pub fn event_handler(&self) -> &'static RawEventHandler {
        self.raw().event_handler()
    }
}

impl<const PRIO: Priority, const CORE: CoreId> SharedStorageProvider<PRIO, CORE>
    for EventHandlerExecutorHandle<PRIO, CORE>
{
    fn shared_storage(&self) -> SharedStorage<PRIO, CORE> {
        // SAFETY: the executor runs at `PRIO` on `CORE`; sharers run at the
        // same priority on the same core.
        unsafe { SharedStorage::from_head(self.raw().local_storage().head()) }
    }
}

#[cfg(all(test, feature = "khal-test"))]
mod tests {
    use super::*;
    use crate::khal;
    use crate::task::{Sleep, TaskPool};
    use crate::time::{Duration, Instant};

    const PRIO: Priority = Priority::interrupt(1);
    const SLEEP: Duration = Duration::from_ticks(1000);

    /// The executor arms the kernel timer for its earliest sleeper and
    /// disarms it once no sleeper is left, so the alarm does not fire
    /// for a wakeup nothing waits for.
    #[test_case]
    fn the_kernel_timer_is_cancelled_when_the_last_sleeper_leaves() {
        static EXECUTOR: EventHandlerExecutor<PRIO> = EventHandlerExecutor::new();
        static POOL: TaskPool<Sleep, 1> = TaskPool::new();

        let executor = EXECUTOR.init().build();
        let deadline = Instant::now() + SLEEP;
        let join = executor.spawn(
            POOL.alloc()
                .unwrap()
                .attach(|| Sleep::sleep_until(deadline)),
        );

        // The spawn raises the handler; its poll parks the task and arms
        // the kernel timer.
        khal::pump();
        assert!(!join.is_finished());
        assert_eq!(khal::state().wakeup, Some(deadline.as_ticks()));

        // The abort queues one more poll, which drops the sleeper.
        join.abort();
        khal::pump();
        assert!(POOL.alloc().is_some());
        assert_eq!(khal::state().wakeup, None);
    }
}
