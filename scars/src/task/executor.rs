//! The executor core and its erased handle.
//!
//! [`RawExecutor`] holds the queues one executor polls from: the ready
//! queue, the sleep queue, the finished list, and the pending-ready queue.
//! The first three are touched only from the executor's own context; the
//! pending-ready queue is lock-free and takes wakes from any context. Each
//! executor type supplies the context that runs the poll cycle and the
//! notification that wakes it, as the entries of its `ExecutorVTable`. The
//! `RawExecutor` it embeds records the executor and that vtable, so an
//! [`ExecutorHandle`], a reference to the `RawExecutor`, reaches the
//! executor from anywhere.

use super::JoinHandle;
use super::raw_task::{RawTask, RawTaskHandle, TaskHandle, TaskReadyListTag};
use crate::Priority;
use crate::cell::PinRefCell;
use crate::events::Events;
use crate::kernel::atomic_queue::AtomicQueue;
use crate::kernel::list::LinkedList;
use crate::kernel::scheduler::Scheduler;
use crate::kernel::waiter::WaitQueueTag;
use crate::sync::atomic::{AtomicPtr, Ordering};
use crate::time::Instant;
use core::future::Future;
use core::pin::Pin;

/// Outcome of a poll cycle.
pub struct PollResult {
    /// The earliest sleep deadline among the executor's tasks; the
    /// executor is to be polled again at that instant. `None` with no
    /// sleeping task.
    pub deadline_opt: Option<Instant>,
}

/// The queues an executor polls from, and the dispatch to the executor
/// that embeds them.
pub struct RawExecutor {
    /// The executor embedding this block, the receiver of `vtable`'s
    /// trampolines. Null from `new` until `init`, which the executor runs
    /// before the block is reachable through a `&'static`.
    owner: *const (),
    /// Trampolines of the embedding executor's type; fixed by `new`.
    vtable: &'static ExecutorVTable,
    /// Tasks to poll in the current cycle. The executor's context alone.
    ready_queue: PinRefCell<LinkedList<RawTask, TaskReadyListTag>>,
    /// Tasks with a pending sleep deadline, ordered by `wakeup_time`. The
    /// executor's context alone.
    sleep_queue: PinRefCell<LinkedList<RawTask, WaitQueueTag>>,
    /// Tasks woken from any context; drained into `ready_queue` by `poll`.
    pending_ready_queue: AtomicQueue<RawTask, TaskReadyListTag>,
    /// Tasks past their future whose handle still holds the slot. Shares
    /// the ready-queue link, which a task past its future does not use.
    /// The executor's context alone.
    finished: PinRefCell<LinkedList<RawTask, TaskReadyListTag>>,
    /// Control block of the context running `poll`; null outside it.
    /// Stored by `poll` alone, which runs in the executor's context, and
    /// compared with the caller's block by `is_polling_here` from any
    /// context. A nested `poll` finds it set and raises
    /// `RuntimeError::ExecutorReentered`: it could poll a task whose outer
    /// poll is on the stack.
    polling: AtomicPtr<()>,
}

impl RawExecutor {
    /// A block for an executor of the type `vtable` dispatches to; `init`
    /// binds it to the executor.
    pub(crate) const fn new(vtable: &'static ExecutorVTable) -> RawExecutor {
        RawExecutor {
            owner: core::ptr::null(),
            vtable,
            ready_queue: PinRefCell::new(LinkedList::new()),
            sleep_queue: PinRefCell::new(LinkedList::new()),
            pending_ready_queue: AtomicQueue::new(),
            finished: PinRefCell::new(LinkedList::new()),
            polling: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    /// Bind the block at `this` to `owner`, the executor embedding it.
    ///
    /// # Safety
    /// `this` is the block embedded in `owner`, the `'static` executor of
    /// the type the vtable `new` took dispatches to. Both derive from the
    /// pointer every later access to the executor derives from, and no
    /// reference into the executor exists yet.
    pub(crate) unsafe fn init(this: *mut RawExecutor, owner: *const ()) {
        // SAFETY: `this` is valid for writes, and nothing references the
        // block.
        unsafe { (&raw mut (*this).owner).write(owner) };
    }

    /// Run one poll cycle: move due sleepers to the ready queue, drain the
    /// pending-ready queue, reclaim finished tasks whose handle is gone,
    /// poll every ready task. Returns the earliest remaining sleep
    /// deadline. O(n) in the tasks queued.
    ///
    /// The executor's context alone: the ready, sleep and finished lists
    /// are unsynchronized. A nested call from a task raises
    /// [`RuntimeError::ExecutorReentered`](crate::kernel::RuntimeError::ExecutorReentered).
    pub(crate) fn poll(&'static self) -> PollResult {
        // Relaxed: as in `is_polling_here`.
        if !self.polling.load(Ordering::Relaxed).is_null() {
            crate::runtime_error!(RuntimeError::ExecutorReentered);
        }
        let context = Scheduler::current_execution_context().as_ptr();
        self.polling.store(context.cast_mut(), Ordering::Relaxed);

        self.resume_sleeping_tasks();
        self.resume_pending_tasks();
        self.reclaim_finished_tasks();
        self.poll_ready_tasks();

        let deadline_opt = Pin::static_ref(&self.sleep_queue)
            .borrow()
            .as_ref()
            .head()
            .map(|task| task.wakeup_time.get());

        self.polling.store(core::ptr::null_mut(), Ordering::Relaxed);
        PollResult { deadline_opt }
    }

    /// Whether the calling code is nested in a poll cycle of this
    /// executor. Any context.
    ///
    /// A context is a thread or an interrupt handler, named by its
    /// control block. The event handlers of a core share the block of
    /// the service call's handler, whose drain runs them one at a time,
    /// so none of them runs inside another's poll cycle.
    pub(crate) fn is_polling_here(&self) -> bool {
        let context = Scheduler::current_execution_context().as_ptr();
        // Relaxed: `polling` holds the calling context's block only by that
        // context's own store, which its program order makes visible; a
        // store by another context holds another block or null.
        self.polling.load(Ordering::Relaxed) == context.cast_mut()
    }

    /// Poll each task on the ready queue once. A task past its future is
    /// reclaimed if its handle is gone, else moved to the finished list.
    fn poll_ready_tasks(&'static self) {
        loop {
            let ready_task = Pin::static_ref(&self.ready_queue)
                .borrow_mut()
                .as_mut()
                .pop_front();
            let Some(ready_task) = ready_task else { break };

            let finished = ready_task.poll();

            if finished {
                if ready_task.is_sleep_queued() {
                    Pin::static_ref(&self.sleep_queue)
                        .borrow_mut()
                        .as_mut()
                        .remove(ready_task);
                }

                // The task is not polled again. Reclaim it if its handle is
                // already gone; otherwise it waits on the finished list for
                // the handle's release.
                if !ready_task.try_reclaim() {
                    Pin::static_ref(&self.finished)
                        .borrow_mut()
                        .as_mut()
                        .push_back(ready_task);
                }
            }
        }
    }

    /// Reclaim the finished tasks whose handle has since let go. `poll`
    /// drains the pending-ready queue before this, so a wake's node for a
    /// finished task is popped before its cell is recycled.
    fn reclaim_finished_tasks(&'static self) {
        let mut finished = Pin::static_ref(&self.finished).borrow_mut();
        let mut cursor = finished.as_mut().cursor_front_mut();
        while let Some(task) = cursor.get_item() {
            if !task.is_reclaimable() {
                cursor.move_next();
                continue;
            }
            // Unlinked before the cell is freed.
            cursor.remove_current();
            if !task.try_reclaim() {
                // A wake's node is still queued; the next drain clears it.
                cursor.insert_before(task);
            }
        }
    }

    /// Queue `task` for the next poll cycle. Any context; idempotent. `task`
    /// must belong to this executor.
    pub(crate) fn resume_task(&'static self, task: Pin<&RawTask>) {
        // A failed push means the node is already queued.
        let _ = self.pending_ready_queue.try_push_back(task);
    }

    /// Park `task` on the sleep queue until `deadline`. A task already
    /// parked keeps the earlier of its deadline and `deadline`. The
    /// executor's context alone. O(n) in the sleeping tasks.
    pub(crate) fn task_sleep_until(&'static self, task: Pin<&RawTask>, deadline: Instant) {
        let mut sleep_queue = Pin::static_ref(&self.sleep_queue).borrow_mut();

        let deadline = if task.is_sleep_queued() {
            let current = task.wakeup_time.get();
            let merged = if deadline < current {
                deadline
            } else {
                current
            };
            sleep_queue.as_mut().remove(task);
            merged
        } else {
            deadline
        };
        task.set_wakeup_time(deadline);
        sleep_queue
            .as_mut()
            .insert_after(task, |queue_task| queue_task.wakeup_time.get() <= deadline);
    }

    /// Drain the pending-ready queue into the ready queue. Returns whether
    /// a task became ready. The executor's context alone.
    pub(crate) fn resume_pending_tasks(&'static self) -> bool {
        let mut task_became_ready: bool = false;
        while let Some(pending_ready_task) = self.pending_ready_queue.pop_front() {
            // An aborted task is polled once more, for the executor to drop
            // its future. A node for a task past its future is a stale wake
            // and is discarded.
            if pending_ready_task.is_running() || pending_ready_task.is_aborted() {
                task_became_ready = true;
                if !pending_ready_task.is_ready_queued() {
                    Pin::static_ref(&self.ready_queue)
                        .borrow_mut()
                        .as_mut()
                        .push_back(pending_ready_task);
                }
            }
        }

        task_became_ready
    }

    /// Move the tasks whose deadline has passed from the sleep queue to the
    /// ready queue.
    fn resume_sleeping_tasks(&'static self) {
        let now = Instant::now();
        let mut sleep_queue = Pin::static_ref(&self.sleep_queue).borrow_mut();
        loop {
            let head_wakeup_time_opt = sleep_queue
                .as_ref()
                .head()
                .map(|task| task.wakeup_time.get());
            if let Some(head_wakeup_time) = head_wakeup_time_opt {
                if head_wakeup_time <= now {
                    let task = sleep_queue.as_mut().pop_front().unwrap();
                    if !task.is_ready_queued() {
                        Pin::static_ref(&self.ready_queue)
                            .borrow_mut()
                            .as_mut()
                            .push_back(task);
                    }
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }
}

/// Error of `ExecutorHandle::block_on`.
#[derive(Copy, Clone, Debug)]
pub enum BlockOnError {
    /// The executor does not poll in the calling context.
    NotSupported,
}

/// `Copy` handle to an executor: a reference to the [`RawExecutor`] it
/// embeds, which dispatches to it with its type erased. Usable from any
/// context, including another core.
#[derive(Copy, Clone)]
pub struct ExecutorHandle {
    /// The executor's queues and dispatch. Bound, by `from_raw`'s
    /// precondition. Its address identifies the executor; the
    /// executor-confined async primitives bind to it.
    raw: &'static RawExecutor,
}

// SAFETY: the handle is a reference to `'static` executor state. Queue
// operations go through the lock-free pending-ready queue and
// notifications are event sends, so every vtable method is callable from
// any context; `block_on` rejects any caller but the executor's owning
// thread. The rest of `RawExecutor` is crate-private. `is_polling_here`
// reads an atomic from any context; the other callers reach it from the
// executor's context alone, which `task_and_executor` establishes for a
// future polled with a task's waker.
unsafe impl Send for ExecutorHandle {}
unsafe impl Sync for ExecutorHandle {}

impl ExecutorHandle {
    /// The handle of the executor that embeds `raw`.
    ///
    /// # Safety
    /// `raw` is bound: its executor has run `RawExecutor::init` on it.
    #[inline]
    pub(crate) unsafe fn from_raw(raw: &'static RawExecutor) -> Self {
        Self { raw }
    }

    /// The executor's queues. The pending-ready queue may be pushed from
    /// any context; the rest is the executor's context alone.
    pub(crate) fn raw(&self) -> &'static RawExecutor {
        self.raw
    }

    /// Wake the executor to run a poll cycle. Any context.
    pub fn notify(&self) {
        // SAFETY: `owner` is the executor `init` bound in the block, of the
        // type its vtable dispatches to.
        unsafe { (self.raw.vtable.notify)(self.raw.owner) }
    }

    /// Priority of the context that polls the executor's tasks.
    pub fn priority(&self) -> Priority {
        // SAFETY: as in `notify`.
        unsafe { (self.raw.vtable.priority)(self.raw.owner) }
    }

    /// Drive `task_handle` to completion in the calling context.
    /// `Err(NotSupported)` from an executor that does not poll in the
    /// calling context. An executor that does may raise its own
    /// `RuntimeError`s; see
    /// [`ThreadExecutor::block_on`](crate::task::ThreadExecutor::block_on).
    pub(crate) fn block_on(&self, task_handle: &RawTaskHandle) -> Result<(), BlockOnError> {
        match self.raw.vtable.block_on {
            // SAFETY: as in `notify`.
            Some(block_on) => unsafe { block_on(self.raw.owner, task_handle) },
            None => Err(BlockOnError::NotSupported),
        }
    }

    /// Spawn a task onto this executor, which polls it from now on.
    ///
    /// Any context, including another core: the task is pushed onto the
    /// executor's pending-ready queue, which publishes the executor
    /// installed by `set_executor`, and the executor is notified. The
    /// future moves to the executor's context, and its output from there
    /// to the joiner's; a future whose output is not `Send` does not
    /// spawn:
    ///
    /// ```compile_fail,E0277
    /// #![no_std]
    ///
    /// use core::future::Future;
    /// use core::marker::PhantomData;
    /// use core::pin::Pin;
    /// use core::task::{Context, Poll};
    /// use scars::task::{ExecutorHandle, TaskHandle};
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
    /// fn spawn(executor: ExecutorHandle, task: TaskHandle<Token>) {
    ///     let _ = executor.spawn(task);
    /// }
    /// ```
    ///
    /// [`LocalExecutor::spawn`](crate::local::LocalExecutor::spawn) spawns
    /// onto the current context's executor without the `Send` bound.
    pub fn spawn<F: Future + Send>(&self, task_handle: TaskHandle<F>) -> JoinHandle<F::Output>
    where
        F::Output: Send,
    {
        // SAFETY: `F` and `F::Output` are `Send`, so the moves are sound
        // from any context.
        unsafe { self.spawn_local(task_handle) }
    }

    /// [`spawn`](Self::spawn) without the `Send` bound.
    ///
    /// # Safety
    /// The future moves to the executor's context, and its output from
    /// there to the joiner's. The caller must either be in that context
    /// or have `F` and `F::Output` both `Send`.
    pub(crate) unsafe fn spawn_local<F: Future>(
        &self,
        task_handle: TaskHandle<F>,
    ) -> JoinHandle<F::Output> {
        task_handle.as_raw().as_ref().set_executor(*self);
        self.resume_task(task_handle.as_raw().as_ref());
        self.notify();
        JoinHandle::new(task_handle.into_raw())
    }

    /// Send `events` to the executor's tasks. Any context. An executor
    /// without an event source ([`supports_events`](Self::supports_events))
    /// discards them.
    pub fn send_events(&self, events: Events) {
        if let Some(send_events) = self.raw.vtable.send_events {
            // SAFETY: as in `notify`.
            unsafe { send_events(self.raw.owner, events) }
        }
    }

    /// The pending events, left pending; 0 without an event source.
    pub fn peek_events(&self) -> Events {
        match self.raw.vtable.peek_events {
            // SAFETY: as in `notify`.
            Some(peek_events) => unsafe { peek_events(self.raw.owner) },
            None => 0,
        }
    }

    /// Atomically take and return the pending events in `mask`; 0
    /// without an event source.
    pub fn consume_events(&self, mask: Events) -> Events {
        match self.raw.vtable.consume_events {
            // SAFETY: as in `notify`.
            Some(consume_events) => unsafe { consume_events(self.raw.owner, mask) },
            None => 0,
        }
    }

    /// Atomically take `mask` if every event in it is pending, and return
    /// whether it was; `false` without an event source.
    pub fn consume_all_events(&self, mask: Events) -> bool {
        match self.raw.vtable.consume_all_events {
            // SAFETY: as in `notify`.
            Some(consume_all_events) => unsafe { consume_all_events(self.raw.owner, mask) },
            None => false,
        }
    }

    /// Queue `task` for the executor's next poll cycle. Sends no
    /// notification: the cycle runs on the executor's next
    /// [`notify`](Self::notify). Any context; idempotent. `task` must
    /// belong to this executor. A caller outside the crate queues no
    /// task:
    ///
    /// ```compile_fail,E0624
    /// #![no_std]
    ///
    /// use core::future::Future;
    /// use scars::task::{ExecutorHandle, TaskHandle};
    ///
    /// fn queue<F: Future>(executor: ExecutorHandle, task: &TaskHandle<F>) {
    ///     executor.resume_task(task.as_ref());
    /// }
    /// ```
    pub(crate) fn resume_task(&self, task: Pin<&RawTask>) {
        // SAFETY: as in `notify`.
        unsafe { (self.raw.vtable.resume_task)(self.raw.owner, task) }
    }

    /// Whether the executor has an event source: `send_events` delivers,
    /// and `peek_events` and `consume_events` report pending events.
    pub fn supports_events(&self) -> bool {
        self.raw.vtable.send_events.is_some()
    }

    /// Whether the calling thread is the one that polls this executor's
    /// tasks, so that the executor makes no progress while that thread
    /// blocks. `false` from an interrupt context, and for an executor that
    /// runs at interrupt priority.
    pub fn is_driven_by_current_thread(&self) -> bool {
        // SAFETY: as in `notify`.
        unsafe { (self.raw.vtable.is_driven_by_current_thread)(self.raw.owner) }
    }
}

/// Entry points of an executor type, built by the type as a `const` and
/// fixed in its `RawExecutor` by `new`. Every entry takes the `owner` that
/// `RawExecutor::init` bound, a `&'static` executor of that type, and is
/// `unsafe` to call with any other pointer.
pub(crate) struct ExecutorVTable {
    /// Wake the polling context to run a poll cycle. Any context.
    pub(crate) notify: unsafe fn(*const ()),
    /// Priority of the polling context.
    pub(crate) priority: unsafe fn(*const ()) -> Priority,
    /// Whether the calling thread polls the executor's tasks.
    pub(crate) is_driven_by_current_thread: unsafe fn(*const ()) -> bool,
    /// Queue a task for the next poll cycle without notifying the polling
    /// context. Any context; idempotent.
    pub(crate) resume_task: unsafe fn(*const (), Pin<&RawTask>),
    /// Drive a task to completion in the calling context; `None` for an
    /// executor that does not, whose `block_on` reports `NotSupported`.
    pub(crate) block_on: Option<unsafe fn(*const (), &RawTaskHandle) -> Result<(), BlockOnError>>,
    /// Send events to the executor's tasks. This and the other event
    /// entries are all `Some` for an executor with an event source and
    /// all `None` for one without.
    pub(crate) send_events: Option<unsafe fn(*const (), Events)>,
    /// The pending events, left pending.
    pub(crate) peek_events: Option<unsafe fn(*const ()) -> Events>,
    /// Atomically take and return the pending events in a mask.
    pub(crate) consume_events: Option<unsafe fn(*const (), Events) -> Events>,
    /// Atomically take a mask if every event in it is pending, and report
    /// whether it was.
    pub(crate) consume_all_events: Option<unsafe fn(*const (), Events) -> bool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "khal-test")]
    use crate::task::Sleep;
    use crate::task::task_pool::TaskPool;
    #[cfg(feature = "khal-test")]
    use crate::time::Duration;
    use core::future::Future;
    use core::task::{Context, Poll, Waker};
    use static_cell::ConstStaticCell;

    /// Drives `RawExecutor` from the test body: `notify` does nothing, and
    /// a poll cycle is one `raw.poll()` call.
    struct TestExecutor {
        raw: RawExecutor,
    }

    impl TestExecutor {
        const fn new() -> TestExecutor {
            TestExecutor {
                raw: RawExecutor::new(&Self::EXECUTOR_VTABLE),
            }
        }

        /// Take the executor out of `cell` and bind its queues to it.
        fn claim(cell: &'static ConstStaticCell<TestExecutor>) -> &'static TestExecutor {
            let this: *mut TestExecutor = cell.take();
            // SAFETY: `this` is the executor just claimed from its static
            // cell, referenced nowhere else; `raw` is built with its
            // vtable.
            unsafe { RawExecutor::init(&raw mut (*this).raw, this as *const ()) };
            // SAFETY: `this` is bound, and every access from here on is
            // shared.
            unsafe { &*this }
        }

        /// Erased handle to the executor.
        fn handle(&'static self) -> ExecutorHandle {
            // SAFETY: every test reaches the executor through `claim`,
            // which binds `raw`.
            unsafe { ExecutorHandle::from_raw(&self.raw) }
        }
    }

    /// [`ExecutorVTable`] for the test executor: `notify` does nothing,
    /// and the test body runs the poll cycles.
    impl TestExecutor {
        const EXECUTOR_VTABLE: ExecutorVTable = ExecutorVTable {
            notify: Self::vt_notify,
            priority: Self::vt_priority,
            is_driven_by_current_thread: Self::vt_is_driven_by_current_thread,
            resume_task: Self::vt_resume_task,
            block_on: None,
            send_events: None,
            peek_events: None,
            consume_events: None,
            consume_all_events: None,
        };

        fn vt_notify(_owner: *const ()) {}

        fn vt_priority(_owner: *const ()) -> Priority {
            Priority::thread(1)
        }

        // Driven by the test itself.
        fn vt_is_driven_by_current_thread(_owner: *const ()) -> bool {
            true
        }

        /// # Safety
        /// `owner` is the executor `claim` bound.
        unsafe fn vt_resume_task(owner: *const (), task: Pin<&RawTask>) {
            // SAFETY: the caller's guarantee; the executor is `'static`.
            let executor = unsafe { &*(owner as *const TestExecutor) };
            executor.raw.resume_task(task);
        }
    }

    // SAFETY: the unit tests are single-threaded, and the mock HAL neither
    // dispatches interrupts nor performs context switches.
    unsafe impl Send for TestExecutor {}
    unsafe impl Sync for TestExecutor {}

    #[cfg(feature = "khal-test")]
    const SLEEP: Duration = Duration::from_millis(10);

    struct ReadyNow;

    impl Future for ReadyNow {
        type Output = u32;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<u32> {
            Poll::Ready(7)
        }
    }

    /// Wakes itself on its only poll, so its wakeup node lands in the
    /// pending-ready queue at the same moment it finishes.
    struct ReadyNowWithWake;

    impl Future for ReadyNowWithWake {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            cx.waker().wake_by_ref();
            Poll::Ready(())
        }
    }

    /// Needs the mock HAL's clock control to reach the deadline.
    #[cfg(feature = "khal-test")]
    #[test_case]
    fn a_sleeping_task_waits_until_its_deadline() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<Sleep, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| Sleep::sleep(SLEEP)));

        // The first poll parks the task on the sleep queue and reports the
        // deadline the executor should wake at.
        let result = executor.raw.poll();
        assert!(!join.is_finished());
        assert!(result.deadline_opt.is_some());

        // Polling again before the deadline leaves it parked.
        executor.raw.poll();
        assert!(!join.is_finished());

        crate::khal::advance(SLEEP.as_ticks());
        let result = executor.raw.poll();
        assert!(join.is_finished());
        assert!(result.deadline_opt.is_none());
    }

    /// An aborted task may be parked in the sleep queue. The poll that drops
    /// its future unlinks it from there before the slot is recycled.
    #[cfg(feature = "khal-test")]
    #[test_case]
    fn an_aborted_sleeping_task_leaves_the_sleep_queue() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<Sleep, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| Sleep::sleep(SLEEP)));
        executor.raw.poll();
        let task: *const RawTask = join.raw_for_test().as_ref().get_ref();
        assert!(unsafe { &*task }.is_sleep_queued());

        join.abort();
        let result = executor.raw.poll();
        assert!(!unsafe { &*task }.is_sleep_queued());
        assert!(result.deadline_opt.is_none());
        assert!(POOL.alloc().is_some());
    }

    /// Pending on its first poll, re-queueing itself through the waker, then
    /// ready.
    struct ReadyOnSecondPoll {
        polls: u32,
    }

    impl Future for ReadyOnSecondPoll {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            let this = self.get_mut();
            this.polls += 1;
            if this.polls > 1 {
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }

    /// Never completes, re-queueing itself so the executor keeps polling it.
    struct NeverReady;

    impl Future for NeverReady {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }

    /// `TaskPool::alloc` scans every cell looking for a free one, so it walks
    /// slots that already hold live tasks the executor has queued.
    #[test_case]
    fn allocating_a_slot_leaves_a_queued_task_reachable() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<ReadyOnSecondPoll, 2> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let first = executor.handle().spawn(
            POOL.alloc()
                .unwrap()
                .attach(|| ReadyOnSecondPoll { polls: 0 }),
        );

        // Claiming the second slot walks the first, which is queued.
        let second = executor.handle().spawn(
            POOL.alloc()
                .unwrap()
                .attach(|| ReadyOnSecondPoll { polls: 0 }),
        );

        executor.raw.poll();
        assert!(!first.is_finished());
        assert!(!second.is_finished());

        executor.raw.poll();
        assert!(first.is_finished());
        assert!(second.is_finished());
    }

    #[test_case]
    fn the_executor_frees_a_detached_task_when_it_finishes() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<ReadyOnSecondPoll, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor.handle().spawn(
            POOL.alloc()
                .unwrap()
                .attach(|| ReadyOnSecondPoll { polls: 0 }),
        );

        executor.raw.poll();
        assert!(!join.is_finished());

        // Dropping the handle while the task runs detaches it; the slot
        // stays allocated.
        drop(join);
        assert!(POOL.alloc().is_none());

        // The poll that finishes it drops the unread output and reaps the
        // slot.
        executor.raw.poll();
        assert!(POOL.alloc().is_some());
    }

    #[test_case]
    fn the_executor_frees_a_cancelled_task() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<NeverReady, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| NeverReady));

        executor.raw.poll();
        assert!(!join.is_finished());

        // `abort` cancels and detaches, but leaves the task queued.
        join.abort();
        assert!(POOL.alloc().is_none());

        // The next poll drops the future and reaps the slot.
        executor.raw.poll();
        assert!(POOL.alloc().is_some());
    }

    #[test_case]
    fn poll_runs_a_spawned_task_and_the_handle_frees_its_slot() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<ReadyNow, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| ReadyNow));
        assert!(!join.is_finished());

        executor.raw.poll();
        assert!(join.is_finished());

        // The slot stays the handle's until it gives it up.
        assert!(POOL.alloc().is_none());
        drop(join);
        // Dropping the handle marks the `COMPLETED` slot detached; the next
        // poll drops the unread output and reaps the slot.
        assert!(POOL.alloc().is_none());
        executor.raw.poll();
        assert!(POOL.alloc().is_some());
    }

    /// A task that wakes itself on its final poll leaves a pending-ready
    /// node behind. Reclaiming the slot (`COMPLETED`, detached) discards the
    /// node; left queued, it would point at the recycled slot, which the
    /// next poll would treat as a live task.
    #[test_case]
    fn freeing_a_finished_task_drops_its_pending_wakeup_node() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<ReadyNowWithWake, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| ReadyNowWithWake));

        executor.raw.poll();
        assert!(join.is_finished());

        // Dropping the handle marks the `COMPLETED` slot detached. The
        // self-wake already queued its stale node; the executor discards it
        // when it reclaims the slot.
        drop(join);
        assert!(POOL.alloc().is_none());
        executor.raw.poll();
        assert!(POOL.alloc().is_some());
    }

    /// The join handle takes a finished task's output, and the emptied cell
    /// is handed to the executor to recycle.
    #[test_case]
    fn join_reads_the_output_and_the_slot_is_reclaimed() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<ReadyNow, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let mut join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| ReadyNow));

        executor.raw.poll();
        assert!(join.is_finished());

        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(Pin::new(&mut join).poll(&mut cx), Poll::Ready(7));

        // The join moved the value out and marked the slot DRAINED; the next
        // poll reaps it.
        assert!(POOL.alloc().is_none());
        executor.raw.poll();
        assert!(POOL.alloc().is_some());
    }

    /// A joiner whose waker reads the output when woken, as a
    /// higher-priority thread joiner on the same core does when `finish`
    /// resumes it.
    static JOINER_HANDLE: crate::sync::atomic::AtomicPtr<JoinHandle<u32>> =
        crate::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
    static JOINER_SAW: crate::sync::atomic::AtomicU32 =
        crate::sync::atomic::AtomicU32::new(u32::MAX);

    const JOINER_WAKER_VTABLE: core::task::RawWakerVTable = core::task::RawWakerVTable::new(
        |data| core::task::RawWaker::new(data, &JOINER_WAKER_VTABLE),
        joiner_wake,
        joiner_wake,
        |_| {},
    );

    fn joiner_wake(_: *const ()) {
        let handle = unsafe { &*JOINER_HANDLE.load(crate::sync::atomic::Ordering::Relaxed) };
        let mut output = Poll::Pending;
        handle.try_read_output(&mut output, Waker::noop());
        if let Poll::Ready(value) = output {
            JOINER_SAW.store(value, crate::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test_case]
    fn a_joiner_woken_by_the_finishing_poll_reads_the_written_output() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<ReadyNow, 1> = TaskPool::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| ReadyNow));
        let handle = &join;
        JOINER_HANDLE.store(
            handle as *const _ as *mut _,
            crate::sync::atomic::Ordering::Relaxed,
        );

        let waker = unsafe {
            Waker::from_raw(core::task::RawWaker::new(
                core::ptr::null(),
                &JOINER_WAKER_VTABLE,
            ))
        };
        let mut output = Poll::Pending;
        handle.try_read_output(&mut output, &waker);
        assert!(output.is_pending());

        executor.raw.poll();
        assert_eq!(JOINER_SAW.load(crate::sync::atomic::Ordering::Relaxed), 7);

        // The joiner took the output, so this handle no longer holds the slot.
        drop(join);
        executor.raw.poll();
        assert!(POOL.alloc().is_some());
    }

    /// A builder claims the cell; dropping it without attaching a future
    /// gives the cell back.
    #[test_case]
    fn a_builder_dropped_without_attaching_frees_the_cell() {
        static POOL: TaskPool<NeverReady, 1> = TaskPool::new();

        let builder = POOL.alloc().unwrap();
        assert!(POOL.alloc().is_none());

        drop(builder);
        assert!(POOL.alloc().is_some());
    }

    /// A task attached but never spawned has no executor to poll it; the
    /// drop of its handle frees the slot.
    #[test_case]
    fn a_never_spawned_running_task_frees_its_slot_on_handle_drop() {
        static POOL: TaskPool<NeverReady, 1> = TaskPool::new();

        let handle = POOL.alloc().unwrap().attach(|| NeverReady);
        assert!(POOL.alloc().is_none());

        drop(handle);
        assert!(POOL.alloc().is_some());
    }

    /// Counts drops of a task's future and of its output, so a double or
    /// missing drop is observable.
    struct DropCounts {
        future: crate::sync::atomic::AtomicU32,
        output: crate::sync::atomic::AtomicU32,
    }

    impl DropCounts {
        const fn new() -> DropCounts {
            DropCounts {
                future: crate::sync::atomic::AtomicU32::new(0),
                output: crate::sync::atomic::AtomicU32::new(0),
            }
        }

        fn get(&self) -> (u32, u32) {
            (
                self.future.load(crate::sync::atomic::Ordering::Relaxed),
                self.output.load(crate::sync::atomic::Ordering::Relaxed),
            )
        }
    }

    struct CountedOutput(&'static DropCounts);

    impl Drop for CountedOutput {
        fn drop(&mut self) {
            self.0
                .output
                .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
        }
    }

    struct CountedFuture {
        counts: &'static DropCounts,
        polls_before_ready: u32,
    }

    impl Drop for CountedFuture {
        fn drop(&mut self) {
            self.counts
                .future
                .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
        }
    }

    impl Future for CountedFuture {
        type Output = CountedOutput;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<CountedOutput> {
            let this = self.get_mut();
            if this.polls_before_ready == 0 {
                return Poll::Ready(CountedOutput(this.counts));
            }
            this.polls_before_ready -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }

    /// Wakes itself on its only poll and completes with a counted output,
    /// so its node is still queued at the moment the output goes live.
    struct CountedReadyNowWithWake(&'static DropCounts);

    impl Drop for CountedReadyNowWithWake {
        fn drop(&mut self) {
            self.0
                .future
                .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
        }
    }

    impl Future for CountedReadyNowWithWake {
        type Output = CountedOutput;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<CountedOutput> {
            cx.waker().wake_by_ref();
            Poll::Ready(CountedOutput(self.0))
        }
    }

    /// A wake that saw the task running may land its node as the task
    /// finishes, and the node may still be queued after the handle is gone.
    /// The cell is not recycled while the node points at it: the reclaim
    /// declines, and the drain that pops the node lets the next succeed.
    #[test_case]
    fn a_finished_task_is_not_reclaimed_while_a_wake_node_is_queued() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<CountedReadyNowWithWake, 1> = TaskPool::new();
        static COUNTS: DropCounts = DropCounts::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor.handle().spawn(
            POOL.alloc()
                .unwrap()
                .attach(|| CountedReadyNowWithWake(&COUNTS)),
        );
        // Finishes with its self-wake node still in the pending-ready queue.
        executor.raw.poll();
        assert!(join.is_finished());
        assert_eq!(COUNTS.get(), (1, 0));

        let raw: *const RawTask = join.raw_for_test().as_ref().get_ref();
        drop(join);
        let task = unsafe { Pin::new_unchecked(&*raw) };

        // Detached and finished, but the node is queued: the reclaim
        // declines.
        assert!(!task.try_reclaim());
        assert_eq!(COUNTS.get(), (1, 0));
        assert!(POOL.alloc().is_none());

        // The drain pops the node; the reclaim that follows succeeds.
        executor.raw.poll();
        assert_eq!(COUNTS.get(), (1, 1));
        assert!(POOL.alloc().is_some());
    }

    #[test_case]
    fn a_joined_task_drops_each_field_once() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<CountedFuture, 1> = TaskPool::new();
        static COUNTS: DropCounts = DropCounts::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let mut join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| CountedFuture {
                counts: &COUNTS,
                polls_before_ready: 0,
            }));

        executor.raw.poll();
        assert_eq!(COUNTS.get(), (1, 0));

        let mut cx = Context::from_waker(Waker::noop());
        let output = match Pin::new(&mut join).poll(&mut cx) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("join pending after the task finished"),
        };
        drop(output);
        assert_eq!(COUNTS.get(), (1, 1));

        // The handle gave the slot up with the output; the executor recycles
        // it without dropping anything further.
        drop(join);
        executor.raw.poll();
        assert_eq!(COUNTS.get(), (1, 1));
        assert!(POOL.alloc().is_some());
    }

    #[test_case]
    fn a_detached_task_drops_each_field_once() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<CountedFuture, 1> = TaskPool::new();
        static COUNTS: DropCounts = DropCounts::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| CountedFuture {
                counts: &COUNTS,
                polls_before_ready: 1,
            }));

        executor.raw.poll();
        drop(join);
        assert_eq!(COUNTS.get(), (0, 0));

        // The finishing poll drops the future, then the unread output as it
        // reclaims the slot.
        executor.raw.poll();
        assert_eq!(COUNTS.get(), (1, 1));
        assert!(POOL.alloc().is_some());
    }

    #[test_case]
    fn an_aborted_task_has_its_future_dropped_by_the_executor() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        static POOL: TaskPool<CountedFuture, 1> = TaskPool::new();
        static COUNTS: DropCounts = DropCounts::new();
        let executor = TestExecutor::claim(&EXECUTOR);

        let join = executor
            .handle()
            .spawn(POOL.alloc().unwrap().attach(|| CountedFuture {
                counts: &COUNTS,
                polls_before_ready: 4,
            }));

        executor.raw.poll();
        join.abort();

        // `abort` leaves the future to the executor.
        assert_eq!(COUNTS.get(), (0, 0));

        // The executor's poll drops it and reclaims the slot.
        executor.raw.poll();
        assert!(POOL.alloc().is_some());
        assert_eq!(COUNTS.get(), (1, 0));
    }

    #[test_case]
    fn a_never_spawned_task_drops_its_future_once() {
        static POOL: TaskPool<CountedFuture, 1> = TaskPool::new();
        static COUNTS: DropCounts = DropCounts::new();

        let handle = POOL.alloc().unwrap().attach(|| CountedFuture {
            counts: &COUNTS,
            polls_before_ready: 1,
        });
        drop(handle);
        assert_eq!(COUNTS.get(), (1, 0));
        assert!(POOL.alloc().is_some());
    }

    #[test_case]
    fn a_never_spawned_aborted_task_drops_its_future_once() {
        static POOL: TaskPool<CountedFuture, 1> = TaskPool::new();
        static COUNTS: DropCounts = DropCounts::new();

        let handle = POOL.alloc().unwrap().attach(|| CountedFuture {
            counts: &COUNTS,
            polls_before_ready: 1,
        });
        // What `JoinHandle::abort` does, on a task no spawn has wrapped yet.
        assert!(handle.as_raw().abort());
        drop(handle);
        assert_eq!(COUNTS.get(), (1, 0));
        assert!(POOL.alloc().is_some());
    }

    /// Allocates from its own pool while being polled, as a task that
    /// spawns a sibling does. The walk crosses this task's own cell while
    /// the trampoline holds its future, so the claim may reference only the
    /// state word.
    struct AllocsFromOwnPool;

    static SIBLING_POOL: TaskPool<AllocsFromOwnPool, 2> = TaskPool::new();

    impl Future for AllocsFromOwnPool {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            let builder = SIBLING_POOL.alloc().expect("second cell free");
            drop(builder.attach(|| AllocsFromOwnPool));
            Poll::Ready(())
        }
    }

    #[test_case]
    fn a_task_can_allocate_from_its_own_pool_while_being_polled() {
        static EXECUTOR: ConstStaticCell<TestExecutor> = ConstStaticCell::new(TestExecutor::new());
        let executor = TestExecutor::claim(&EXECUTOR);
        let join = executor
            .handle()
            .spawn(SIBLING_POOL.alloc().unwrap().attach(|| AllocsFromOwnPool));
        executor.raw.poll();
        assert!(join.is_finished());
    }
}
