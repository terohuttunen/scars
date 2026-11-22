//! Executor polled from an event handler.
//!
//! An [`EventHandlerExecutor`] runs its poll cycle in a software interrupt
//! at an interrupt priority, on one core. Spawns and wakes from any context
//! raise the handler with `EXECUTOR_WAKEUP_EVENT`; sleep deadlines arm an
//! [`EventTimer`] that sends the same event. Tasks on it may wait for
//! events through [`WaitForEvents`](crate::task::WaitForEvents), and may
//! not block. A task holds no guard of a scoped ceiling lock, an
//! interrupt lock or a spin lock across an `.await` that returns
//! `Pending`: the handler returns with the guard held, which raises
//! `RuntimeError::LockHeldAtHandlerReturn`.

use super::JoinHandle;
use super::executor::{ExecutorHandle, ExecutorVTable, RawExecutor};
use super::raw_task::{RawTask, TaskHandle};
use crate::Priority;
use crate::events::{EXECUTOR_WAKEUP_EVENT, Events, raw::RawEventHandler, sender::EventReceiver};
use crate::kernel::hal::CoreId;
use crate::kernel::scheduler::EventTimer;
use crate::local::{
    ConstLocalCell, Joined, Linked, LocalCell, LocalStorage, OwnStorage, SharedStorage, Unlinked,
};
use core::future::Future;
use core::marker::PhantomData;
use core::pin::Pin;
use static_cell::ConstStaticCell;

/// The state an [`EventHandlerExecutor`] claims. Built only by
/// `EventHandlerExecutor::new`, into its static cell, and reached only
/// through the claim, after its `init` has bound `raw`.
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
}

impl RawEventHandlerExecutor {
    const fn new(priority: Priority, core: CoreId) -> Self {
        Self {
            raw: RawExecutor::new(&Self::EXECUTOR_VTABLE),
            event_handler: RawEventHandler::new(priority, core, Self::executor_poll_handler),
            event_timer: EventTimer::new(core),
        }
    }

    /// Install the executor's own address, `this`, as its handler's
    /// argument and as its queues' owner.
    ///
    /// # Safety
    /// `this` points at the executor, claimed from its static cell, which
    /// it never leaves; every later access to it derives from `this`, and
    /// no reference into it exists yet.
    unsafe fn init(this: *mut Self) {
        let owner = this as *mut ();
        // SAFETY: `executor_poll_handler` casts `owner` back to `Self`,
        // whose handler-side state is synchronized for any context. The
        // `&mut` to the handler ends with the call.
        unsafe { (*this).event_handler.init(owner) };
        // SAFETY: `this` is valid for writes and nothing references the
        // executor; `raw` is built with this type's vtable.
        unsafe { RawExecutor::init(&raw mut (*this).raw, owner) };
        // SAFETY: `raw` is bound, and stays in the static cell for good.
        let handle = unsafe { ExecutorHandle::from_raw(&*(&raw const (*this).raw)) };
        // SAFETY: the executor polls in its own handler's context, which
        // has not run: nothing raises it before the executor's handle
        // exists.
        unsafe { (*this).event_handler.set_executor(handle) };
    }

    /// Erased handle to the executor, whose queues `init` has bound.
    pub(crate) fn handle(&'static self) -> ExecutorHandle {
        // SAFETY: `self` is reached only through the claim, whose `init`
        // binds `raw`.
        unsafe { ExecutorHandle::from_raw(&self.raw) }
    }

    /// Spawn a task onto this executor. Any context; the future moves to
    /// the handler's context, and its output from there to the joiner's.
    pub fn spawn<F: Future + Send>(
        &'static self,
        task_handle: TaskHandle<F>,
    ) -> JoinHandle<F::Output>
    where
        F::Output: Send,
    {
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

    /// Send `events` to the executor's tasks. Any context.
    pub fn send_events(&'static self, events: Events) {
        self.event_handler.send_events(events);
    }

    /// The event handler the poll cycle runs in.
    pub fn event_handler(&'static self) -> &'static RawEventHandler {
        &self.event_handler
    }

    /// Handler body: take `EXECUTOR_WAKEUP_EVENT`, run a poll cycle, and
    /// arm the timer for the earliest sleep deadline it reports, or cancel
    /// it when it reports none. The events sent to the tasks stay pending.
    fn executor_poll_handler(raw_ptr: *mut ()) {
        // SAFETY: `raw_ptr` is the executor's own address, installed by
        // `init`; the executor lives in a static cell.
        let raw = unsafe { &*(raw_ptr as *const RawEventHandlerExecutor) };
        // Taken ahead of the cycle: a wake during it sets the event again
        // and queues the handler for another run.
        raw.event_handler.consume_events(EXECUTOR_WAKEUP_EVENT);
        let poll_result = raw.raw.poll();

        // SAFETY: the executor is in a static cell and never moves.
        let timer: Pin<&'static EventTimer> = unsafe { Pin::new_unchecked(&raw.event_timer) };
        match poll_result.deadline_opt {
            Some(deadline) => {
                timer.arm(deadline, raw.event_handler.sender(), EXECUTOR_WAKEUP_EVENT)
            }
            None => timer.cancel(),
        }
    }
}

// SAFETY: the executor lives in a static cell and is mutated by `init`
// alone before its handler can run; after that only from its handler on
// `CORE`, apart from the atomic pending-ready queue and the event word.
unsafe impl Send for RawEventHandlerExecutor {}
unsafe impl Sync for RawEventHandlerExecutor {}

/// [`ExecutorVTable`] for this executor. Every entry takes the `owner`
/// that `init` bound: the executor's own address.
impl RawEventHandlerExecutor {
    const EXECUTOR_VTABLE: ExecutorVTable = ExecutorVTable {
        notify: Self::vt_notify,
        priority: Self::vt_priority,
        is_driven_by_current_thread: Self::vt_is_driven_by_current_thread,
        resume_task: Self::vt_resume_task,
        block_on: None,
        send_events: Some(Self::vt_send_events),
        peek_events: Some(Self::vt_peek_events),
        consume_events: Some(Self::vt_consume_events),
        consume_all_events: Some(Self::vt_consume_all_events),
    };

    /// The executor `owner` points at.
    ///
    /// # Safety
    /// `owner` is the address `init` bound.
    unsafe fn from_owner(owner: *const ()) -> &'static Self {
        // SAFETY: `init` bound the executor's own address, and the
        // executor stays in its static cell.
        unsafe { &*(owner as *const Self) }
    }

    /// # Safety
    /// As for [`from_owner`](Self::from_owner).
    unsafe fn vt_notify(owner: *const ()) {
        // SAFETY: the caller's guarantee.
        let this = unsafe { Self::from_owner(owner) };
        this.event_handler.send_events(EXECUTOR_WAKEUP_EVENT);
    }

    /// # Safety
    /// As for [`from_owner`](Self::from_owner).
    unsafe fn vt_priority(owner: *const ()) -> Priority {
        // SAFETY: the caller's guarantee.
        let this = unsafe { Self::from_owner(owner) };
        this.event_handler.priority()
    }

    // Polled by the core's service call, never by a thread.
    fn vt_is_driven_by_current_thread(_owner: *const ()) -> bool {
        false
    }

    /// # Safety
    /// As for [`from_owner`](Self::from_owner).
    unsafe fn vt_resume_task(owner: *const (), task: Pin<&RawTask>) {
        // SAFETY: the caller's guarantee.
        let this = unsafe { Self::from_owner(owner) };
        this.raw.resume_task(task);
    }

    /// # Safety
    /// As for [`from_owner`](Self::from_owner).
    unsafe fn vt_send_events(owner: *const (), events: Events) {
        // SAFETY: the caller's guarantee.
        let this = unsafe { Self::from_owner(owner) };
        this.event_handler.send_events(events);
    }

    /// # Safety
    /// As for [`from_owner`](Self::from_owner).
    unsafe fn vt_peek_events(owner: *const ()) -> Events {
        // SAFETY: the caller's guarantee.
        let this = unsafe { Self::from_owner(owner) };
        this.event_handler.peek_pending_events()
    }

    /// # Safety
    /// As for [`from_owner`](Self::from_owner).
    unsafe fn vt_consume_events(owner: *const (), mask: Events) -> Events {
        // SAFETY: the caller's guarantee.
        let this = unsafe { Self::from_owner(owner) };
        this.event_handler.consume_events(mask)
    }

    /// # Safety
    /// As for [`from_owner`](Self::from_owner).
    unsafe fn vt_consume_all_events(owner: *const (), mask: Events) -> bool {
        // SAFETY: the caller's guarantee.
        let this = unsafe { Self::from_owner(owner) };
        this.event_handler.consume_all_events(mask)
    }
}

/// Executor polled from an event handler at interrupt priority `PRIO` on
/// core `CORE`. `PRIO` must be an interrupt priority up to
/// `MAX_INTERRUPT_PRIORITY`; asserted by `new`.
pub struct EventHandlerExecutor<const PRIO: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    raw: ConstStaticCell<RawEventHandlerExecutor>,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerExecutor<PRIO, CORE> {
    /// Fails compilation where evaluated for a `PRIO` other than an
    /// interrupt priority up to `MAX_INTERRUPT_PRIORITY`.
    const PRIO_SUPPORTED: () = {
        assert!(
            PRIO.is_interrupt(),
            "Event handler executor priority must be an interrupt priority"
        );
        assert!(
            PRIO.is_supported(),
            "Event handler executor priority must be at most MAX_INTERRUPT_PRIORITY"
        );
    };

    /// `PRIO` must be an interrupt priority up to
    /// `MAX_INTERRUPT_PRIORITY`; any other fails to compile.
    pub const fn new() -> EventHandlerExecutor<PRIO, CORE> {
        let () = Self::PRIO_SUPPORTED;
        EventHandlerExecutor {
            raw: ConstStaticCell::new(RawEventHandlerExecutor::new(PRIO, CORE)),
        }
    }

    /// Claim the executor and return its builder. Panics on a second
    /// call.
    pub fn init(&'static self) -> EventHandlerExecutorBuilder<PRIO, CORE> {
        let this: *mut RawEventHandlerExecutor = self.raw.take();
        // SAFETY: `this` is the executor just claimed from its static
        // cell, referenced nowhere else.
        unsafe { RawEventHandlerExecutor::init(this) };
        // SAFETY: `this` is bound, and every access from here on is
        // shared.
        EventHandlerExecutorBuilder::new(unsafe { &*this })
    }
}

/// `EventHandlerExecutor::new` rejects a thread priority.
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::Priority;
/// use scars::task::EventHandlerExecutor;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = EventHandlerExecutor::<{ Priority::thread(1) }>::new();
/// }
/// ```
#[cfg(doctest)]
struct NewRejectsPrio;

/// Configures an [`EventHandlerExecutor`] between `init` and `build`. `S`
/// is the storage state: the builder links cells into the executor's
/// storage or joins a storage group, never both.
#[must_use = "a claimed executor is reached through the handle `build` returns"]
pub struct EventHandlerExecutorBuilder<
    const PRIO: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
    S = Unlinked,
> {
    raw: &'static RawEventHandlerExecutor,
    _storage: PhantomData<S>,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerExecutorBuilder<PRIO, CORE> {
    pub(crate) fn new(raw: &'static RawEventHandlerExecutor) -> Self {
        Self {
            raw,
            _storage: PhantomData,
        }
    }

    /// Join `group`: the executor and its tasks resolve every
    /// entry through the group's list. See [`crate::local`].
    pub fn share_storage_with(
        self,
        group: SharedStorage<PRIO, CORE>,
    ) -> EventHandlerExecutorBuilder<PRIO, CORE, Joined> {
        self.raw.event_handler.local_storage.join(group.storage());
        self.into_state()
    }
}

impl<const PRIO: Priority, const CORE: CoreId, S: OwnStorage>
    EventHandlerExecutorBuilder<PRIO, CORE, S>
{
    /// Initialize `cell` with `init` and link it into the executor's
    /// storage. Raises `RuntimeError::LocalStorageDuplicate` if the storage
    /// holds an entry of type `T`. `init` runs in the calling context and
    /// its value moves to the executor's.
    pub fn with_local<T: Send + 'static>(
        self,
        cell: &'static LocalCell<T>,
        init: impl FnOnce() -> T,
    ) -> EventHandlerExecutorBuilder<PRIO, CORE, Linked> {
        self.raw
            .event_handler
            .local_storage
            .head()
            .put_init_with(cell, init);
        self.into_state()
    }

    /// Take `cell` and link it into the executor's storage. Raises
    /// `RuntimeError::LocalStorageDuplicate` if the storage holds an entry
    /// of type `T`.
    pub fn with_const_local<T: 'static>(
        self,
        cell: &'static ConstLocalCell<T>,
    ) -> EventHandlerExecutorBuilder<PRIO, CORE, Linked> {
        self.raw.event_handler.local_storage.head().put_take(cell);
        self.into_state()
    }
}

impl<const PRIO: Priority, const CORE: CoreId, S> EventHandlerExecutorBuilder<PRIO, CORE, S> {
    /// The builder in storage state `T`.
    fn into_state<T>(self) -> EventHandlerExecutorBuilder<PRIO, CORE, T> {
        EventHandlerExecutorBuilder {
            raw: self.raw,
            _storage: PhantomData,
        }
    }

    /// Return the executor's handle.
    pub fn build(self) -> EventHandlerExecutorHandle<PRIO, CORE> {
        EventHandlerExecutorHandle { raw: self.raw }
    }

    /// The interrupt priority the poll cycle runs at.
    pub fn priority(&self) -> Priority {
        self.raw.priority()
    }
}

/// `EventHandlerExecutorBuilder::with_local` does not link a value that
/// is not `Send`.
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use core::marker::PhantomData;
/// use scars::Priority;
/// use scars::local::LocalCell;
/// use scars::task::EventHandlerExecutorBuilder;
///
/// struct Token(PhantomData<*const ()>);
///
/// static TOKEN: LocalCell<Token> = LocalCell::new();
///
/// fn link(builder: EventHandlerExecutorBuilder<{ Priority::interrupt(1) }>) {
///     let _ = builder.with_local(&TOKEN, || Token(PhantomData));
/// }
/// ```
#[cfg(doctest)]
struct WithLocalTakesSend;

/// `EventHandlerExecutorBuilder` links cells into its own storage or joins
/// a storage group, never both.
///
/// ```compile_fail,E0599
/// #![no_std]
///
/// use scars::local::{ConstLocalCell, SharedStorage};
/// use scars::task::EventHandlerExecutorBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: EventHandlerExecutorBuilder<{ Priority::interrupt(1) }>,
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
/// use scars::task::EventHandlerExecutorBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: EventHandlerExecutorBuilder<{ Priority::interrupt(1) }>,
///     group: SharedStorage<{ Priority::interrupt(1) }, { CoreId::DEFAULT }>,
/// ) {
///     let _ = builder.share_storage_with(group).with_const_local(&CELL);
/// }
/// ```
#[cfg(doctest)]
struct LinksOrJoins;

/// Owner of a built [`EventHandlerExecutor`].
pub struct EventHandlerExecutorHandle<
    const PRIO: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> {
    raw: &'static RawEventHandlerExecutor,
}

impl<const PRIO: Priority, const CORE: CoreId> EventHandlerExecutorHandle<PRIO, CORE> {
    fn raw(&self) -> &'static RawEventHandlerExecutor {
        self.raw
    }

    /// Spawn a task onto this executor. Any context; the future moves to
    /// the handler's context, and its output from there to the joiner's.
    pub fn spawn<F: Future + Send>(&self, task_handle: TaskHandle<F>) -> JoinHandle<F::Output>
    where
        F::Output: Send,
    {
        self.raw().spawn(task_handle)
    }

    /// Erased handle to the executor.
    pub fn handle(&self) -> ExecutorHandle {
        self.raw().handle()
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

/// `EventHandlerExecutorHandle::spawn` does not spawn a future whose
/// output is not `Send`.
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use core::future::Future;
/// use core::marker::PhantomData;
/// use core::pin::Pin;
/// use core::task::{Context, Poll};
/// use scars::Priority;
/// use scars::task::{EventHandlerExecutorHandle, TaskHandle};
///
/// struct Token;
///
/// impl Future for Token {
///     type Output = PhantomData<*const ()>;
///
///     fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
///         Poll::Ready(PhantomData)
///     }
/// }
///
/// fn spawn(
///     executor: &EventHandlerExecutorHandle<{ Priority::interrupt(1) }>,
///     task: TaskHandle<Token>,
/// ) {
///     let _ = executor.spawn(task);
/// }
/// ```
#[cfg(doctest)]
struct SpawnTakesSendOutput;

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

    /// A poll cycle takes the `EXECUTOR_WAKEUP_EVENT` that raised it; the
    /// events sent to the executor's tasks stay pending.
    #[test_case]
    fn a_poll_cycle_takes_its_wakeup() {
        const SENT: Events = 1 << 0;
        static EXECUTOR: EventHandlerExecutor<PRIO> = EventHandlerExecutor::new();
        static POOL: TaskPool<core::future::Ready<()>, 1> = TaskPool::new();

        let executor = EXECUTOR.init().build();
        let join = executor.spawn(POOL.alloc().unwrap().attach(|| core::future::ready(())));
        executor.handle().send_events(SENT);

        khal::pump();
        assert!(join.is_finished());
        assert_eq!(executor.handle().peek_events(), SENT);
    }
}
