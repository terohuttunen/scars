//! Task storage and its lifecycle.
//!
//! A task lives in a [`TaskPool`](crate::task::TaskPool) or
//! [`TaskSet`](crate::task::TaskSet) cell as a `Task<F>`: a non-generic
//! [`RawTask`] control block alongside the future and its output. The
//! control block is const-constructed with the cell and never dropped, so
//! a `Waker` clone or a queue node that outlives the task always resolves
//! to initialized storage; each `Task::init` overwrites it for the next
//! generation.
//!
//! # The state word
//!
//! `state` holds the cell's lifecycle in its low three bits and the
//! `DETACHED` flag in the bit above them. What a cell holds in each
//! lifecycle, and so what each transition has to drop:
//!
//! | lifecycle   | future | output |
//! | ----------- | ------ | ------ |
//! | `FREE`      | —      | —      |
//! | `UNINIT`    | —      | —      |
//! | `RUNNING`   | live   | —      |
//! | `COMPLETED` | —      | live   |
//! | `ABORTED`   | live   | —      |
//! | `DRAINED`   | —      | —      |
//!
//! `DETACHED` records that the handle is gone. The handle's release and the
//! executor's `finish` and `retire` are read-modify-writes on the one word,
//! so each sees the other's result. The handle may take the output in
//! `COMPLETED` without `DETACHED`, and in no other state. `COMPLETED`,
//! `ABORTED` and `DRAINED` with `DETACHED` tell the executor what it drops
//! on reclaiming the cell: the output, the future, or nothing.
//!
//! # Transitions
//!
//! The lifecycle moves by compare-exchange, carrying `DETACHED` across:
//!
//! | from        | to          | by                                                    |
//! | ----------- | ----------- | ----------------------------------------------------- |
//! | `FREE`      | `UNINIT`    | `TaskAlloc::alloc`, claiming the cell                 |
//! | `UNINIT`    | `RUNNING`   | `Task::init`, once the future is written              |
//! | `UNINIT`    | `FREE`      | a `TaskBuilder` dropped without attaching             |
//! | `RUNNING`   | `COMPLETED` | the poll, once the future completes                   |
//! | `RUNNING`   | `ABORTED`   | `JoinHandle::abort`                                   |
//! | `ABORTED`   | `DRAINED`   | the executor's next poll, after dropping the future   |
//! | `COMPLETED` | `DRAINED`   | a join taking the output                              |
//! | `COMPLETED` | `FREE`      | the executor, after unlinking and dropping the output |
//! | `DRAINED`   | `FREE`      | the executor, after unlinking                         |
//!
//! `DETACHED` is set once, by the handle's drop, with a fetch-or.
//!
//! # Reclaiming a cell
//!
//! The future is dropped only in the executor's poll cycle; an abort from
//! another context leaves a poll in progress to return. A spawned task's
//! cell is freed only by its executor, and only once the handle is gone:
//! the handle keeps the slot through a join or an abort and gives it up in
//! its drop alone. A task past its future stays on its executor's finished
//! list until then. The handle's fetch-or of `DETACHED` is its last access
//! to the cell; after it the handle notifies the executor, which reclaims
//! the task from that list. An aborted task is queued for one more poll by
//! `try_cancel`, while the handle still holds the slot, so that the
//! executor drops the future. The handle frees a cell itself only when the
//! task was never spawned: there is then no executor and no queue to
//! unlink from.
//!
//! `lock` covers the two accesses by a context that does not hold the
//! slot: a `Waker` firing after the task is gone (`try_resume` against
//! `try_reclaim`), and the joiner's waker slot (`try_join` against
//! `finish`).

use super::{ExecutorHandle, TaskVTable};
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::atomic_queue::*;
use crate::kernel::list::{LinkedListTag, Node, impl_linked};
use crate::kernel::waiter::{WaitQueueEntryHandler, WaitQueueTag};
use crate::sync::SpinLock;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::time::Instant;
use core::cell::Cell;
use core::future::Future;
use core::marker::PhantomData;
use core::pin::Pin;
use core::task::{Poll, RawWaker, RawWakerVTable, Waker};

pub struct TaskReadyListTag;

impl LinkedListTag for TaskReadyListTag {}

/// No task; `claim` may take the cell.
pub const ASYNC_TASK_STATE_FREE: u32 = 0;
/// Claimed; the future is not yet written.
pub const ASYNC_TASK_STATE_UNINIT: u32 = 1;
/// The future is live and polled by the executor.
pub const ASYNC_TASK_STATE_RUNNING: u32 = 2;
/// The future completed and was dropped; the output is live. A
/// [`JoinHandle`](crate::task::JoinHandle) may take it while it holds the
/// slot.
pub const ASYNC_TASK_STATE_COMPLETED: u32 = 3;
/// Cancelled by [`JoinHandle::abort`](crate::task::JoinHandle::abort). The
/// future is live; the executor drops it on its next poll of the task.
pub const ASYNC_TASK_STATE_ABORTED: u32 = 4;
/// The future is dropped and there is no output: the task was aborted, or
/// a join took the value. The executor unlinks and frees.
pub const ASYNC_TASK_STATE_DRAINED: u32 = 5;
/// The lifecycle bits of the state word.
pub const ASYNC_TASK_STATE_MASK: u32 = 0x7;
/// The handle has been dropped. Set by `RawTask::release`. The executor
/// reclaims a task only with this set.
pub const ASYNC_TASK_DETACHED: u32 = 1 << 3;

/// The non-generic half of a task: its lifecycle state, its executor, the
/// intrusive links for the executor's queues, and the joiner's waker slot.
/// Const-constructed with the pool cell and never dropped; `init` primes it
/// for each generation.
pub struct RawTask {
    /// The state word: an `ASYNC_TASK_STATE_*` lifecycle, moved by the
    /// transitions in the module docs, and `ASYNC_TASK_DETACHED`. Readable
    /// in every state, `FREE` included; `claim` reads it to find a free
    /// cell.
    pub(crate) state: AtomicU32,
    /// `None` between `Task::init` and the spawn, and again once the slot
    /// is freed. Written by `set_executor` and `set_free` under `lock`; a
    /// `Waker` clone that outlives the task reads it under the same lock
    /// and finds nothing to push to. A holder of the slot, the executor or
    /// the handle, reads it without the lock: the value is set before the
    /// executor first sees the task and cleared after the handle is gone.
    executor: Cell<Option<ExecutorHandle>>,
    /// In the executor's ready queue while the task runs, and in its
    /// finished list once the task is past its future. The executor's
    /// context alone.
    ready_list_link: Node<RawTask, TaskReadyListTag>,
    /// In the executor's sleep queue while a sleep deadline is pending,
    /// ordered by `wakeup_time`. The executor's context alone.
    sleep_list_link: Node<RawTask, WaitQueueTag>,
    /// In the executor's pending-ready queue between a wake and the drain
    /// that moves the task to the ready queue. Pushed from any context.
    pending_ready_list_link: AtomicNode<RawTask, TaskReadyListTag>,
    /// The sleep deadline while on the sleep queue. Written by
    /// `task_sleep_until` in the executor's context.
    pub(super) wakeup_time: Cell<Instant>,
    /// The enclosing `Task<F>`, for the vtable trampolines. Reachable only
    /// by a holder of the slot.
    task_ptr: *mut (),
    /// Trampolines for the future type of the enclosing `Task<F>`.
    vtable: &'static TaskVTable,
    /// Serializes `try_resume` against `try_reclaim`, and `try_join`
    /// against `finish`. Covers `executor` for readers that do not hold
    /// the slot, and `on_result_waker`.
    lock: SpinLock,
    /// The joiner's waker, registered by `try_join` and taken by `finish`.
    /// Under `lock`.
    on_result_waker: Cell<Option<Waker>>,
    _pinned: core::marker::PhantomPinned,
}

impl RawTask {
    /// Build a control block for a slot in the `FREE` state.
    pub(super) const fn new(vtable: &'static TaskVTable) -> RawTask {
        RawTask {
            state: AtomicU32::new(ASYNC_TASK_STATE_FREE),
            executor: Cell::new(None),
            ready_list_link: Node::new(),
            sleep_list_link: Node::new(),
            pending_ready_list_link: AtomicNode::new(),
            wakeup_time: Cell::new(Instant::ZERO),
            task_ptr: core::ptr::null_mut(),
            vtable,
            lock: SpinLock::new(),
            on_result_waker: Cell::new(None),
            _pinned: core::marker::PhantomPinned,
        }
    }

    /// Prime the control block for a new generation of the cell at
    /// `task_ptr`, and publish it as `RUNNING`. The caller has written the
    /// future. Every field is set, the link nodes included.
    ///
    /// `state` and `executor` are written through a shared reference: a
    /// `Waker` clone from an earlier generation may read them at any time.
    /// The remaining fields are written in place, and are reachable only
    /// by a holder of the slot.
    ///
    /// # Safety
    /// `this` must point at the control block of the claimed cell at
    /// `task_ptr`, and the caller must hold the claim.
    pub(super) unsafe fn init(this: *const RawTask, task_ptr: *mut ()) {
        // SAFETY: `this` is a pool cell's control block, which is always
        // initialized.
        let raw = unsafe { &*this };
        raw.executor.set(None);
        raw.on_result_waker.set(None);
        // SAFETY: the cell is claimed, so no list or queue holds a node of
        // it: the executor unlinks a task from all of them before it frees
        // the cell, and a never-spawned task is never linked. The plain
        // writes over the nodes' atomics race with nothing: every access to
        // them waits for `RUNNING`, published last. The rest is reachable
        // only by a holder of the slot, which the caller is.
        unsafe {
            let this = this.cast_mut();
            (&raw mut (*this).ready_list_link).write(Node::new());
            (&raw mut (*this).sleep_list_link).write(Node::new());
            (&raw mut (*this).pending_ready_list_link).write(AtomicNode::new());
            (&raw mut (*this).task_ptr).write(task_ptr);
        }

        // Release: pairs with the Acquire in `lifecycle`, so a reader that
        // observes `RUNNING` sees the future and the primed block.
        raw.state.store(ASYNC_TASK_STATE_RUNNING, Ordering::Release);
    }

    /// Take a free slot from `FREE`, moving it to `UNINIT` until
    /// [`Task::init`](super::Task::init) publishes the future. Any context.
    ///
    /// Reaches only the state word: the cell may hold a live task that
    /// another context is polling, so no reference to anything else in it
    /// is formed before the claim is won.
    ///
    /// # Safety
    /// `this` must point at the `RawTask` of a pool cell, which is always
    /// initialized.
    pub(crate) unsafe fn claim(this: *const RawTask) -> bool {
        // SAFETY: a place projection to the state word, which is atomic and
        // readable in every lifecycle.
        let state = unsafe { &*(&raw const (*this).state) };
        // Acquire: pairs with the Release in `set_free`, so the claimant
        // sees the previous generation's teardown.
        state
            .compare_exchange(
                ASYNC_TASK_STATE_FREE,
                ASYNC_TASK_STATE_UNINIT,
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    /// Return a claimed cell that no future was attached to: transition
    /// `UNINIT -> FREE`.
    pub(super) fn unclaim(&self) {
        self.require_transition(ASYNC_TASK_STATE_UNINIT, ASYNC_TASK_STATE_FREE);
    }

    /// Poll the task's future through its vtable; `true` once the task is
    /// past its future. Called from the executor's poll cycle alone; the
    /// future is polled through a unique reference.
    pub(crate) fn poll(&self) -> bool {
        // SAFETY: `task_ptr` is the enclosing cell, and the caller is its
        // executor's poll cycle.
        unsafe { (self.vtable.poll)(self.task_ptr) }
    }

    /// Whether the handle is gone and nothing is left to poll, so the
    /// executor may reclaim the slot: `COMPLETED` or `DRAINED`, detached.
    pub(crate) fn is_reclaimable(&self) -> bool {
        // Acquire: pairs with the `AcqRel` fetch-or in `release`, so a
        // joiner's read of the output is complete before the cell is
        // recycled.
        let state = self.state.load(Ordering::Acquire);
        state & ASYNC_TASK_DETACHED != 0
            && matches!(
                Self::lifecycle_of(state),
                ASYNC_TASK_STATE_COMPLETED | ASYNC_TASK_STATE_DRAINED
            )
    }

    /// Reclaim the task if [`is_reclaimable`](Self::is_reclaimable): drop
    /// an unread output and free the cell. The caller has unlinked the task
    /// from its lists. Also `false` while a pending-ready node is queued
    /// for the task, since it points at the cell; the reclaim succeeds
    /// once the drain has popped it.
    pub(crate) fn try_reclaim(&self) -> bool {
        if !self.is_reclaimable() {
            return false;
        }
        {
            // Held against `try_resume`, whose `is_running` check and push
            // are two atomic steps under this lock. A wake between them saw
            // the task running and still pushes, which `is_linked` alone
            // cannot tell from "not pushed"; taking the lock waits it out.
            // A wake that takes the lock later sees the task stopped and
            // pushes nothing.
            let _guard = self.lock.lock();
            if self.pending_ready_list_link.is_linked() {
                return false;
            }
        }
        if self.is_completed() {
            self.drop_output();
        }
        self.set_free();
        true
    }

    /// Queue a running task for another poll, returning the executor to
    /// notify. `None` for a task that is not running: a `Waker` clone can
    /// outlive its task, and when it fires the slot may be freed or
    /// re-issued to another task. Any context.
    pub(crate) fn try_resume(&self) -> Option<ExecutorHandle> {
        // Held against `set_free`, which clears the executor and publishes
        // the slot as claimable: a push must not land on a node that the
        // next `init` resets.
        let _guard = self.lock.lock();

        if !self.is_running() {
            return None;
        }
        let executor = self.executor.get()?;

        // `RawExecutor::resume_task` pushes without notifying. A
        // notification reaches the scheduler, and is sent by the caller
        // once the lock is released.
        // SAFETY: a pool cell never moves.
        executor
            .raw()
            .resume_task(unsafe { Pin::new_unchecked(self) });
        Some(executor)
    }

    /// Set the sleep deadline. The executor's context alone.
    pub(crate) fn set_wakeup_time(&self, wakeup_time: Instant) {
        self.wakeup_time.set(wakeup_time);
    }

    /// The executor the task is spawned on; `None` between [`Task::init`]
    /// and the spawn. Read without `lock`, so the caller must hold the slot:
    /// the executor while it polls the task, or the handle.
    pub(crate) fn get_executor(&self) -> Option<ExecutorHandle> {
        self.executor.get()
    }

    /// Install the executor handle. Called once by the spawn path, before
    /// the task is pushed onto any queue.
    pub(crate) fn set_executor(&self, executor: ExecutorHandle) {
        // Held against `try_resume`, which reads `executor` under it.
        let _guard = self.lock.lock();
        self.executor.set(Some(executor));
    }

    /// Whether the task is in the executor's ready queue or finished list.
    /// The executor's context alone.
    pub(crate) fn is_ready_queued(&self) -> bool {
        self.ready_list_link.in_list()
    }

    /// Whether the task is in the executor's sleep queue. The executor's
    /// context alone.
    pub(crate) fn is_sleep_queued(&self) -> bool {
        self.sleep_list_link.in_list()
    }

    /// The executor of a running task; `None` once the task is past
    /// `RUNNING`, and before its spawn. Any context.
    pub(crate) fn running_executor(&self) -> Option<ExecutorHandle> {
        // Held against `set_free`, which clears `executor` and publishes
        // the slot as claimable.
        let _guard = self.lock.lock();
        if self.is_running() {
            self.executor.get()
        } else {
            None
        }
    }

    /// The lifecycle bits of a state word.
    fn lifecycle_of(state: u32) -> u32 {
        state & ASYNC_TASK_STATE_MASK
    }

    /// The current lifecycle, without `DETACHED`.
    fn lifecycle(&self) -> u32 {
        // Acquire: pairs with the Release of every transition, each of
        // which publishes what the cell holds in the new lifecycle (the
        // primed block behind `RUNNING`, the output behind `COMPLETED`).
        Self::lifecycle_of(self.state.load(Ordering::Acquire))
    }

    /// Whether the task is `RUNNING`, and so its future is polled.
    pub(crate) fn is_running(&self) -> bool {
        self.lifecycle() == ASYNC_TASK_STATE_RUNNING
    }

    /// Whether the task is `COMPLETED`: the output is live. A join reads it
    /// while the handle lives; detached, the executor drops it.
    pub(crate) fn is_completed(&self) -> bool {
        self.lifecycle() == ASYNC_TASK_STATE_COMPLETED
    }

    /// Whether the task is `ABORTED`: the future is live until the
    /// executor's next poll drops it.
    pub(crate) fn is_aborted(&self) -> bool {
        self.lifecycle() == ASYNC_TASK_STATE_ABORTED
    }

    /// Whether the task is `DRAINED`: no future and no output.
    pub(crate) fn is_drained(&self) -> bool {
        self.lifecycle() == ASYNC_TASK_STATE_DRAINED
    }

    /// Free the slot: transition to `FREE`, so `claim` may take it. The
    /// executor calls this after unlinking the task from its queues.
    pub(crate) fn set_free(&self) {
        // Held against `try_resume`: once this returns, a stale wake finds
        // neither a running task nor an executor.
        let _guard = self.lock.lock();
        self.executor.set(None);
        // Release: pairs with the Acquire in `claim`.
        self.state.store(ASYNC_TASK_STATE_FREE, Ordering::Release);
    }

    /// Publish the output: transition `RUNNING -> COMPLETED` and wake the
    /// joiner. The caller has dropped the future and written the output.
    /// Returns `false` if an abort moved the task out of `RUNNING`; the
    /// caller then drops the output it wrote.
    pub(super) fn finish(&self) -> bool {
        if self
            .transition(ASYNC_TASK_STATE_RUNNING, ASYNC_TASK_STATE_COMPLETED)
            .is_err()
        {
            return false;
        }

        // Held against `try_join`: a joiner registered before this take is
        // woken; one that takes the lock after has observed `COMPLETED` and
        // registers nothing.
        let joiner = {
            let _guard = self.lock.lock();
            self.on_result_waker.take()
        };

        // Waking reaches the scheduler, so it stays outside the lock.
        if let Some(waker) = joiner {
            waker.wake();
        }
        true
    }

    /// The transition `from -> to`; raises `KernelPanic::TaskState` when
    /// the cell's lifecycle state is not `from`.
    #[track_caller]
    fn require_transition(&self, from: u32, to: u32) {
        if let Err(state) = self.transition(from, to) {
            kernel_panic(&KernelPanic::TaskState {
                expected: from,
                found: Self::lifecycle_of(state),
            });
        }
    }

    /// Move the lifecycle `from -> to`, carrying `DETACHED` across and
    /// retrying while the handle sets it. `Err` carries the word observed
    /// once the lifecycle is not `from`.
    fn transition(&self, from: u32, to: u32) -> Result<(), u32> {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            if Self::lifecycle_of(state) != from {
                return Err(state);
            }
            let target = (state & !ASYNC_TASK_STATE_MASK) | to;
            // AcqRel: the Release publishes what the cell holds in `to`,
            // paired with the Acquire in `lifecycle`; the Acquire pairs
            // with the previous transition's Release.
            match self.state.compare_exchange_weak(
                state,
                target,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(current) => state = current,
            }
        }
    }

    /// Give up the handle's claim on the slot. A join or an abort leaves
    /// the slot with the handle; this releases it, and the executor
    /// reclaims it.
    ///
    /// One fetch-or sets `DETACHED`, the handle's last access to the cell;
    /// the word it returns is the lifecycle the handle detached from. A
    /// running task finishes on its own: the poll that completes it carries
    /// the flag into `COMPLETED`, after which the executor frees the slot. A
    /// task past its future is on the executor's finished list; the
    /// executor is notified to reclaim it.
    fn release(&self) {
        let Some(executor) = self.executor.get() else {
            return self.free_unspawned();
        };
        // AcqRel: the Release pairs with the Acquire in `is_reclaimable`,
        // ordering a joiner's read of the output before the executor's
        // reclaim. Nothing after the fetch-or reads the cell.
        let before = self.state.fetch_or(ASYNC_TASK_DETACHED, Ordering::AcqRel);
        if Self::lifecycle_of(before) != ASYNC_TASK_STATE_RUNNING {
            executor.notify();
        }
    }

    /// Free a task that was never spawned. The handle holds it alone: there
    /// is no executor to poll it, drop its future or recycle its cell, and
    /// no queue node to unlink.
    fn free_unspawned(&self) {
        if self.is_completed() {
            self.drop_output();
        } else if !self.is_drained() {
            // SAFETY: running or aborted, so the future is live, and with
            // no executor nothing else can reach it.
            unsafe { (self.vtable.drop_future)(self.task_ptr) };
        }
        self.set_free();
    }

    /// Drop the output of a `COMPLETED` task. Called by the executor when it
    /// reclaims a detached slot, and by the release of a never-spawned
    /// handle in that state.
    pub(crate) fn drop_output(&self) {
        // SAFETY: `task_ptr` is the enclosing cell, in `COMPLETED`, and the
        // caller holds the output alone: the executor of a detached task,
        // or the handle of one that was never spawned.
        unsafe { (self.vtable.drop_output)(self.task_ptr) };
    }

    /// Whether the output is ready for the handle to read. `true` when the
    /// task is `COMPLETED`; the caller then moves the value out and calls
    /// [`claim_output`](Self::claim_output). Otherwise registers `waker` to
    /// be woken by [`finish`](Self::finish).
    pub(super) fn try_join(&self, waker: &Waker) -> bool {
        // Held against `finish`, across the check and the registration: a
        // `COMPLETED` published between them is followed by `finish`'s take
        // of the waker, which waits for this lock.
        let _guard = self.lock.lock();

        // Acquire: pairs with the `AcqRel` transition in `finish`, which is
        // not under `lock`; the caller reads the output on `true`.
        if Self::lifecycle_of(self.state.load(Ordering::Acquire)) == ASYNC_TASK_STATE_COMPLETED {
            return true;
        }
        self.on_result_waker.set(Some(waker.clone()));
        false
    }

    /// Mark the output as taken: transition `COMPLETED -> DRAINED`. The
    /// caller has moved the value out.
    pub(crate) fn claim_output(&self) {
        self.require_transition(ASYNC_TASK_STATE_COMPLETED, ASYNC_TASK_STATE_DRAINED);
    }

    /// Move a running task to `ABORTED` and queue it for one more poll, in
    /// which the executor drops the future. A poll of the task in progress
    /// in another context runs to its return. The slot stays the handle's
    /// until it drops. Returns whether this call cancelled the task; a task
    /// already past `RUNNING` is unchanged.
    pub(crate) fn try_cancel(&self) -> bool {
        if self
            .transition(ASYNC_TASK_STATE_RUNNING, ASYNC_TASK_STATE_ABORTED)
            .is_err()
        {
            return false;
        }
        // A task that was never spawned has no executor; the handle's
        // release drops its future.
        if let Some(executor) = self.executor.get() {
            // SAFETY: a pool cell never moves.
            executor.resume_task(unsafe { Pin::new_unchecked(self) });
            executor.notify();
        }
        true
    }

    /// Record that the executor has dropped an aborted task's future:
    /// transition `ABORTED -> DRAINED`. The executor's poll alone moves a
    /// task out of `ABORTED`; a `DETACHED` set by the handle's release is
    /// carried across.
    pub(super) fn retire(&self) {
        self.require_transition(ASYNC_TASK_STATE_ABORTED, ASYNC_TASK_STATE_DRAINED);
    }
}

/// The entries of every task waker. A `static`, so its address identifies
/// a task waker: [`RawTask::from_waker`] compares a waker's vtable with it.
static TASK_WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(
    RawTask::waker_clone,
    RawTask::waker_wake,
    RawTask::waker_wake,
    RawTask::waker_drop,
);

/// The [`RawWaker`] a task is polled with. Its data pointer is the control
/// block, which outlives every generation of the task, so a `Waker` clone
/// that fires late finds a state that says the task is gone.
impl RawTask {
    /// A waker for this task. Waking queues the task on its executor and
    /// notifies it; any context.
    pub fn waker(&self) -> Waker {
        // SAFETY: the vtable functions take `data` as `*const RawTask`, and
        // the control block is `'static`, so the waker and its clones stay
        // valid.
        unsafe {
            Waker::from_raw(RawWaker::new(
                self as *const _ as *const (),
                &TASK_WAKER_VTABLE,
            ))
        }
    }

    /// The task `waker` wakes. Raises `ForeignWaker` for a waker that
    /// [`waker`](Self::waker) did not build.
    pub(crate) fn from_waker(waker: &Waker) -> &'static RawTask {
        if !core::ptr::eq(waker.vtable(), &TASK_WAKER_VTABLE) {
            crate::runtime_error!(RuntimeError::ForeignWaker);
        }
        // SAFETY: the vtable is the task wakers', so `waker` built the
        // waker with a control block as its data; the block is `'static`.
        unsafe { &*(waker.data() as *const RawTask) }
    }

    fn waker_clone(data: *const ()) -> RawWaker {
        RawWaker::new(data, &TASK_WAKER_VTABLE)
    }

    fn waker_wake(data: *const ()) {
        // SAFETY: `data` is the control block `waker` built the waker from,
        // which is `'static`.
        let raw = unsafe { &*(data as *const RawTask) };
        if let Some(executor) = raw.try_resume() {
            executor.notify();
        }
    }

    fn waker_drop(_data: *const ()) {}
}

impl WaitQueueEntryHandler for RawTask {
    /// Queue the task and notify its executor. Runs from a notifier in any
    /// context.
    fn on_resume(this: &'static Self) {
        if let Some(executor) = this.try_resume() {
            executor.notify();
        }
    }
}

impl_linked!(ready_list_link, RawTask, TaskReadyListTag);
impl_linked!(sleep_list_link, RawTask, WaitQueueTag);
impl_atomic_linked!(pending_ready_list_link, RawTask, TaskReadyListTag);

/// Holder of a task's slot, with the future type erased. Dropping it
/// releases the slot.
pub struct RawTaskHandle {
    /// The task's control block, which carries the task pointer and vtable
    /// the handle reaches the generic half through. A pool cell, which is
    /// `'static` and never moves.
    raw: *mut RawTask,
}

impl RawTaskHandle {
    pub fn as_ref(&self) -> Pin<&'_ RawTask> {
        // SAFETY: `raw` is a `'static` pool cell that never moves.
        unsafe { Pin::new_unchecked(&*self.raw_task_ptr()) }
    }

    /// Pointer to the task's control block.
    pub(crate) fn raw_task_ptr(&self) -> *mut RawTask {
        self.raw
    }

    /// Whether the task has left `RUNNING`. Any context.
    pub(crate) fn is_finished(&self) -> bool {
        // SAFETY: `raw` is a `'static` pool cell.
        unsafe { !(*self.raw_task_ptr()).is_running() }
    }

    /// Cancel the task; see [`RawTask::try_cancel`]. Returns whether this
    /// call cancelled it. The slot stays this handle's until it drops.
    pub(crate) fn abort(&self) -> bool {
        // SAFETY: `raw` is a `'static` pool cell.
        unsafe { &*self.raw_task_ptr() }.try_cancel()
    }

    /// Move the output into `output` if the task is `COMPLETED`, else
    /// register `waker` to be woken by `finish`.
    ///
    /// # Safety
    /// `T` must be the output type of the task's future.
    pub(super) unsafe fn try_read_output<T>(&self, output: &mut Poll<T>, waker: &Waker) {
        // SAFETY: `raw` is a `'static` pool cell; `task_ptr` is its
        // enclosing `Task<F>` with `F::Output = T`, and this handle holds
        // the slot.
        let raw = unsafe { &*self.raw };
        unsafe {
            (raw.vtable.try_read_output)(raw.task_ptr, output as *mut Poll<T> as *mut (), waker);
        }
    }
}

impl Drop for RawTaskHandle {
    fn drop(&mut self) {
        // Releases the slot; the executor reclaims it. A running task
        // continues to run.
        // SAFETY: `raw` is a `'static` pool cell.
        let raw = unsafe { &*self.raw_task_ptr() };
        raw.release();
    }
}

/// A task between [`attach`](crate::task::task_pool::TaskBuilder::attach)
/// and spawn. Carries the future type: a spawn that may move the task to
/// another context requires `F: Send`. The handle is `!Send`, so the
/// future stays in the context that built it until a spawn moves it.
/// Spawning yields a [`JoinHandle`](crate::task::JoinHandle), which carries
/// the output type.
pub struct TaskHandle<F: Future> {
    raw: RawTaskHandle,
    _phantom: PhantomData<F>,
}

impl<F: Future> TaskHandle<F> {
    pub(crate) fn new(raw: *mut RawTask) -> TaskHandle<F> {
        TaskHandle {
            raw: RawTaskHandle { raw },
            _phantom: PhantomData,
        }
    }

    pub(crate) fn as_raw(&self) -> &'_ RawTaskHandle {
        &self.raw
    }

    /// Erase the future type, for the spawn path's hand-over to a
    /// [`JoinHandle`](crate::task::JoinHandle).
    pub(crate) fn into_raw(self) -> RawTaskHandle {
        self.raw
    }

    pub fn as_ref(&self) -> Pin<&'_ RawTask> {
        self.raw.as_ref()
    }

    /// Whether the task has left `RUNNING`.
    pub fn is_finished(&self) -> bool {
        self.raw.is_finished()
    }

    /// Move the output into `output` if the task is `COMPLETED`, else
    /// register `waker` to be woken when it is.
    pub fn try_read_output(&self, output: &mut Poll<F::Output>, waker: &Waker) {
        // SAFETY: `F::Output` is the task's output type.
        unsafe { self.raw.try_read_output(output, waker) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::task_pool::TaskPool;
    use core::task::Context;

    /// Completes on its first poll, so the task finishes without needing an
    /// executor to re-queue it.
    struct ReadyNow;

    impl Future for ReadyNow {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            Poll::Ready(())
        }
    }

    /// Writes to the task through its own waker, as `Sleep::poll` does when
    /// it registers a deadline.
    struct WritesThroughWaker {
        polls: u32,
    }

    impl Future for WritesThroughWaker {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            let this = self.get_mut();

            let task = RawTask::from_waker(cx.waker());
            task.set_wakeup_time(Instant::ZERO);

            this.polls += 1;
            if this.polls > 1 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }
    }

    /// `poll_ready_tasks` keeps its `Pin<&RawTask>` across the poll and
    /// unlinks the task through it afterwards. The poll reaches `Task<F>`
    /// through the vtable, so the reference must survive the trampoline's
    /// writes to the enclosing task.
    #[test_case]
    fn raw_task_reference_survives_a_poll() {
        static POOL: TaskPool<ReadyNow, 1> = TaskPool::new();

        let handle = POOL.alloc().unwrap().attach(|| ReadyNow);
        let task = handle.as_ref();

        assert!(task.poll());
        assert!(!task.is_sleep_queued());
        assert!(!task.is_ready_queued());
    }

    /// The same, for a future that writes to the task through the waker
    /// while the poll trampoline holds the enclosing `Task<F>`.
    #[test_case]
    fn raw_task_reference_survives_a_poll_that_writes_through_the_waker() {
        static POOL: TaskPool<WritesThroughWaker, 1> = TaskPool::new();

        let handle = POOL
            .alloc()
            .unwrap()
            .attach(|| WritesThroughWaker { polls: 0 });
        let task = handle.as_ref();

        assert!(!task.poll());
        assert!(!task.is_sleep_queued());

        assert!(task.poll());
        assert!(!task.is_sleep_queued());
    }

    /// A value with a destructor, so a leaked output is observable.
    static OUTPUT_DROPS: AtomicU32 = AtomicU32::new(0);

    struct DropCounted {
        drops: &'static AtomicU32,
    }

    impl Drop for DropCounted {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Completes on its only poll, producing a value with a destructor.
    struct ReadyWithOutput;

    impl Future for ReadyWithOutput {
        type Output = DropCounted;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<DropCounted> {
            Poll::Ready(DropCounted {
                drops: &OUTPUT_DROPS,
            })
        }
    }

    /// A task polled directly, without an executor, drops its unread output
    /// when the handle is dropped: the future is dropped in the poll
    /// trampoline and the output by `free_unspawned`.
    #[test_case]
    fn an_unspawned_task_drops_its_unread_output_on_handle_drop() {
        static POOL: TaskPool<ReadyWithOutput, 1> = TaskPool::new();
        OUTPUT_DROPS.store(0, Ordering::SeqCst);

        let handle = POOL.alloc().unwrap().attach(|| ReadyWithOutput);
        let task = handle.as_ref();
        assert!(task.poll());

        drop(handle);
        assert_eq!(OUTPUT_DROPS.load(Ordering::SeqCst), 1);
    }
}
