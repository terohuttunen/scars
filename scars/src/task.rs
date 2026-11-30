//! Tasks: futures polled by an executor.
//!
//! A task is a future in a [`TaskPool`] or [`TaskSet`] cell, spawned onto
//! one executor that polls it until it completes or is aborted. The
//! executor alone polls and drops the future; the cell returns to its
//! storage once the task is finished and its [`JoinHandle`] dropped. A
//! task never changes executor.
//!
//! A [`TaskPool`] holds `N` cells for one future type; a [`TaskSet`] holds
//! one cell per element of a tuple of future types, claimed by that type
//! or by index. [`TaskAlloc`] is the claim of a cell from either, which
//! [`spawn`] and [`block_on`] take.
//!
//! Executors run in one context each: a [`ThreadExecutor`] on the thread
//! that created it, an [`EventHandlerExecutor`] in a software interrupt at
//! an interrupt priority. [`ExecutorHandle`] erases the executor type and
//! is usable from any context, including another core; spawning through it
//! requires `F: Send`. [`LocalExecutor`] resolves the executor of the
//! current context and takes any future.
//!
//! A [`JoinHandle`] is `Send` when its output is. Awaiting it yields the
//! output; joining blocks a thread until the task finishes; dropping it
//! detaches the task, which continues to run.

#[cfg(feature = "async")]
pub mod combinators;
pub mod event_handler_executor;
pub mod executor;
pub mod raw_task;
pub mod sleep;
pub mod task_pool;
pub mod task_set;
#[cfg(feature = "multithreading")]
pub mod thread_executor;
pub mod wait_for_events;
#[cfg(feature = "async")]
pub mod yield_now;

#[cfg(feature = "multithreading")]
use crate::events::{EXECUTOR_WAKEUP_EVENT, EventOptions, WaitEvents};
#[cfg(feature = "multithreading")]
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
#[cfg(feature = "multithreading")]
use crate::thread::ThreadRef;
use core::future::Future;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};

pub use crate::local::LocalExecutor;
#[cfg(feature = "async")]
pub use combinators::{
    Either, Either3, Elapsed, Join, Join3, Select, Select3, Timeout, join, join3, select, select3,
    timeout, with_deadline,
};
pub use event_handler_executor::{
    EventHandlerExecutor, EventHandlerExecutorBuilder, EventHandlerExecutorHandle,
};
pub use executor::ExecutorHandle;
use raw_task::RawTaskHandle;
pub use raw_task::{RawTask, TaskHandle, TaskReadyListTag};
pub use sleep::Sleep;
pub use task_pool::{TaskBuilder, TaskPool};
pub use task_set::{TaskAt, TaskOf, TaskSet, TaskSlot, TaskTuple};
#[cfg(feature = "multithreading")]
pub use thread_executor::{ThreadExecutor, ThreadExecutorBuilder, ThreadExecutorHandle};
pub use wait_for_events::WaitForEvents;
#[cfg(feature = "async")]
pub use yield_now::{YieldNow, yield_now};

/// Entry points of `Task<F>` for its future type, reached from the control
/// block. Each takes the cell as `*mut ()`.
pub struct TaskVTable {
    /// `Task::<F>::vpoll`: polls the future; `true` once the task is past
    /// it.
    poll: unsafe fn(*mut ()) -> bool,

    /// `Task::<F>::try_read_output`: moves the output into a
    /// `*mut Poll<F::Output>` if the task is `COMPLETED`, else registers
    /// the waker.
    try_read_output: unsafe fn(*mut (), *mut (), &Waker) -> (),

    /// `Task::<F>::drop_output`: drops the output of a `COMPLETED` task.
    drop_output: unsafe fn(*mut ()) -> (),

    /// `Task::<F>::drop_future`: drops the future of a task that was never
    /// spawned.
    drop_future: unsafe fn(*mut ()) -> (),
}

/// A task cell of a [`TaskPool`] or [`TaskSet`]: the control block, the
/// future and its output.
pub struct Task<F: Future> {
    /// The non-generic control block.
    raw: RawTask,
    /// Live in `RUNNING` and `ABORTED`. Polled and dropped by the
    /// executor; for a task never spawned, dropped by the handle's release.
    future: MaybeUninit<F>,
    /// Live in `COMPLETED`. Written by the finishing poll; taken by the
    /// joiner, or dropped when the cell is reclaimed.
    output: MaybeUninit<F::Output>,
    _pinned: core::marker::PhantomPinned,
}

impl<F: Future> Task<F> {
    pub const INITIALIZER: Task<F> = Task::<F>::new();

    pub const fn new() -> Task<F> {
        Task {
            raw: RawTask::new(&Self::ASYNC_TASK_VTABLE),
            future: MaybeUninit::uninit(),
            output: MaybeUninit::uninit(),
            _pinned: core::marker::PhantomPinned,
        }
    }

    /// Claim the cell at `this` for a new task; see [`RawTask::claim`].
    ///
    /// # Safety
    /// `this` must point at a task cell.
    pub(crate) unsafe fn claim(this: *mut Task<F>) -> bool {
        // SAFETY: `this` is a task cell, so its control block is
        // initialized.
        unsafe { RawTask::claim(Self::raw_of(this)) }
    }

    /// Give a claimed cell back without attaching a future.
    ///
    /// # Safety
    /// `this` must point at a task cell the caller holds the claim on.
    pub(crate) unsafe fn unclaim(this: *mut Task<F>) {
        // SAFETY: `this` is a task cell, so its control block is
        // initialized.
        unsafe { (*Self::raw_of(this)).unclaim() };
    }

    /// Build the future `future` returns in the claimed cell at `this`,
    /// which `future` returns into, publish it as running, and return the
    /// handle that holds the slot.
    ///
    /// # Safety
    /// `this` must point at a task cell the caller holds the claim on.
    pub(crate) unsafe fn init(this: *mut Task<F>, future: impl FnOnce() -> F) -> TaskHandle<F> {
        // SAFETY: `this` is a claimed task cell: the future slot is
        // uninitialized and reachable only by the claim holder.
        unsafe {
            (*Self::future_of(this)).write(future());
            RawTask::init(Self::raw_of(this), this as *mut ());
            TaskHandle::new(Self::raw_of(this).cast_mut())
        }
    }
}

/// Field projections from a cell pointer.
///
/// No reference to a whole cell is formed. The control block is shared by
/// every context that can reach the task; the future is the executor's
/// during a poll; the output passes from the finishing poll to the joiner,
/// in another context, when `COMPLETED` is published. Each context
/// references only the field the lifecycle grants it, projected from the
/// raw pointer, so no two of those references alias.
impl<F: Future> Task<F> {
    /// # Safety
    /// `this` must point at a pool cell.
    unsafe fn raw_of(this: *mut Task<F>) -> *const RawTask {
        // SAFETY: a place projection through a pointer to a live cell.
        unsafe { &raw const (*this).raw }
    }

    /// # Safety
    /// `this` must point at a pool cell.
    unsafe fn future_of(this: *mut Task<F>) -> *mut MaybeUninit<F> {
        // SAFETY: a place projection through a pointer to a live cell.
        unsafe { &raw mut (*this).future }
    }

    /// # Safety
    /// `this` must point at a pool cell.
    unsafe fn output_of(this: *mut Task<F>) -> *mut MaybeUninit<F::Output> {
        // SAFETY: a place projection through a pointer to a live cell.
        unsafe { &raw mut (*this).output }
    }
}

/// [`TaskVTable`] for this future type. All access to the future and the
/// output goes through these entries.
impl<F: Future> Task<F> {
    pub(super) const ASYNC_TASK_VTABLE: TaskVTable = TaskVTable {
        poll: Self::vpoll,
        try_read_output: Self::try_read_output,
        drop_output: Self::drop_output,
        drop_future: Self::drop_future,
    };

    /// Drop the output of a `COMPLETED` task. Called by the executor when it
    /// reclaims a detached slot, and by the release of a never-spawned
    /// handle; either holds the output alone.
    ///
    /// # Safety
    /// `data` must point at a `Task<F>` in `COMPLETED`, and nothing else may
    /// reach the output afterwards.
    unsafe fn drop_output(data: *mut ()) {
        // SAFETY: `COMPLETED` holds a live output, which the caller holds
        // alone.
        unsafe { (*Self::output_of(data.cast())).assume_init_drop() };
    }

    /// Drop the future of a task that was never spawned.
    ///
    /// # Safety
    /// `data` must point at a `Task<F>` whose future is live (`RUNNING` or
    /// `ABORTED`), with no executor that could poll it.
    unsafe fn drop_future(data: *mut ()) {
        // SAFETY: the future is live, and with no executor nothing else
        // reaches it.
        unsafe { (*Self::future_of(data.cast())).assume_init_drop() };
    }

    /// Drop the future of an aborted task and retire it. Runs in the
    /// executor's poll cycle, the context that polls the future, so no poll
    /// of it is in progress.
    ///
    /// # Safety
    /// `this` must point at the cell whose control block `raw` is, and the
    /// caller must be its executor.
    unsafe fn drop_future_if_aborted(this: *mut Task<F>, raw: &RawTask) {
        if raw.is_aborted() {
            // SAFETY: `ABORTED` holds a live future, and the caller is the
            // executor, which alone drops it.
            unsafe { (*Self::future_of(this)).assume_init_drop() };
            raw.retire();
        }
    }

    /// Poll the future once; `true` once the task is past it. Drops the
    /// future on completion or abort, and writes the output on completion.
    ///
    /// # Safety
    /// `task_ptr` must point at a `Task<F>` pool cell, and the caller must
    /// be its executor's poll cycle.
    unsafe fn vpoll(task_ptr: *mut ()) -> bool {
        let this: *mut Task<F> = task_ptr.cast();
        // SAFETY: `this` is a pool cell.
        let raw = unsafe { &*Self::raw_of(this) };

        // Aborted before this poll started, or a stale queue entry for a
        // task that is already past its future.
        if !raw.is_running() {
            // SAFETY: the caller is the executor.
            unsafe { Self::drop_future_if_aborted(this, raw) };
            return true;
        }

        let waker = raw.waker();
        let mut context = Context::from_waker(&waker);
        // SAFETY: `RUNNING` holds a live future, which is the executor's
        // alone until the poll that drops it; the cell never moves.
        let future = unsafe { Pin::new_unchecked((*Self::future_of(this)).assume_init_mut()) };

        match future.poll(&mut context) {
            Poll::Ready(result) => {
                // `finish` publishes `COMPLETED` with Release; the joiner
                // that observes it sees the output written here.
                // SAFETY: the future is live and the executor's; the output
                // slot is uninitialized in `RUNNING`.
                unsafe { (*Self::future_of(this)).assume_init_drop() };
                unsafe { Self::output_of(this).write(MaybeUninit::new(result)) };
                if !raw.finish() {
                    // SAFETY: aborted while the poll ran; the output written
                    // here is live and unreachable by a joiner.
                    unsafe { (*Self::output_of(this)).assume_init_drop() };
                    raw.retire();
                }
                true
            }
            Poll::Pending => {
                if raw.is_running() {
                    return false;
                }
                // Aborted while the poll ran.
                // SAFETY: the caller is the executor.
                unsafe { Self::drop_future_if_aborted(this, raw) };
                true
            }
        }
    }

    /// Move the output into `output_ptr` if the task is `COMPLETED`, else
    /// register `waker` to be woken by `finish`.
    ///
    /// # Safety
    /// `data` must point at a `Task<F>` pool cell, `output_ptr` at a
    /// `Poll<F::Output>`, and the caller must hold the slot.
    unsafe fn try_read_output(data: *mut (), output_ptr: *mut (), waker: &Waker) {
        let this: *mut Task<F> = data.cast();
        // SAFETY: `this` is a pool cell, and `output_ptr` a
        // `Poll<F::Output>`.
        let raw = unsafe { &*Self::raw_of(this) };
        let output = unsafe { &mut *(output_ptr as *mut Poll<F::Output>) };

        if raw.try_join(waker) {
            // SAFETY: `try_join` observed `COMPLETED` with Acquire, so the
            // finishing poll's write is visible, and the output is the
            // slot holder's to take. `claim_output` marks it taken.
            *output = Poll::Ready(unsafe { (*Self::output_of(this)).assume_init_read() });
            raw.claim_output();
        } else {
            *output = Poll::Pending;
        }
    }
}

/// Handle to a spawned task. Awaiting or [`join`](Self::join)ing it
/// yields the output; [`abort`](Self::abort) cancels the task; dropping it
/// detaches the task, which continues to run. Carries only the output
/// type: the future stays with the executor from spawn on.
pub struct JoinHandle<T> {
    /// `None` once the output is taken or the task aborted; the inner
    /// handle's drop released the slot then.
    raw: Option<RawTaskHandle>,
    _phantom: PhantomData<T>,
}

// SAFETY: the handle is a pointer to a pool cell, and every operation
// through it is sound with the executor in another context: the state word
// is atomic, the joiner slot is under the task's lock, and the output is
// moved out (`T: Send`) only after the finishing poll's `AcqRel` publish.
// Dropping the handle hands the cell to the executor. `new` requires a
// spawned task, so the handle never drops a future; an unspawned future is
// dropped by its `TaskHandle` in the context that built it.
unsafe impl<T: Send> Send for JoinHandle<T> {}

impl<T> JoinHandle<T> {
    /// Wrap a spawned task. The executor must be installed on `raw`: the
    /// handle is `Send`, and the release of a task with no executor drops
    /// the future in the releasing context.
    pub(crate) fn new(raw: RawTaskHandle) -> JoinHandle<T> {
        debug_assert!(
            raw.as_ref().get_executor().is_some(),
            "JoinHandle over a task that was never spawned"
        );
        JoinHandle {
            raw: Some(raw),
            _phantom: PhantomData,
        }
    }

    /// Cancel the task. It is not polled again; its executor drops the
    /// future, running its destructors, on its next poll cycle. A poll of
    /// the task in progress in another context runs to its return. Any
    /// context.
    ///
    /// A task that has already finished is unchanged; the executor drops
    /// its output once the handle is released. Dropping the handle without
    /// `abort` detaches the task, which continues to run.
    pub fn abort(mut self) {
        let Some(raw) = self.raw.take() else {
            return;
        };

        // The release in `raw`'s drop hands the slot to the executor whether
        // or not the cancel landed.
        raw.abort();
    }

    /// Block the calling thread until the task finishes, and take its
    /// output. The task runs on its own executor; this thread waits.
    ///
    /// The slot is handed to the executor when this handle drops and
    /// recycled on the executor's next poll cycle, so it is not reusable
    /// when this returns.
    ///
    /// Thread context only. Raises
    /// [`RuntimeError::NotInThread`](crate::fault::RuntimeError::NotInThread)
    /// from an interrupt handler,
    /// [`RuntimeError::IdleThreadBlocked`](crate::fault::RuntimeError::IdleThreadBlocked)
    /// from the idle thread and
    /// [`RuntimeError::BlockedUnderLock`](crate::fault::RuntimeError::BlockedUnderLock)
    /// for a thread holding the preempt lock or a ceiling lock or running
    /// with interrupts disabled, each whether or not the task has
    /// finished, and
    /// [`RuntimeError::JoinOwnExecutor`](crate::fault::RuntimeError::JoinOwnExecutor)
    /// for an unfinished task on a [`ThreadExecutor`] this thread drives:
    /// the task advances only in this thread's `block_on`, which the wait
    /// never reaches.
    ///
    /// The wait takes the thread's `EXECUTOR_WAKEUP_EVENT`, which also
    /// carries the wakes of a [`ThreadExecutor`] the thread drives. A
    /// join that waited sends the event to the thread again on return.
    #[cfg(feature = "multithreading")]
    pub fn join(mut self) -> T {
        let thread = match Scheduler::current_execution_context() {
            ExecutionContext::Thread(thread) => ThreadRef::new(thread.get_ref()),
            ExecutionContext::Interrupt(_) => {
                crate::runtime_error!(RuntimeError::NotInThread);
            }
        };

        let Some(raw) = self.raw.take() else {
            crate::runtime_error!(RuntimeError::PolledAfterCompletion);
        };
        let waker = thread.waker();
        let mut waited = false;

        loop {
            let mut output = Poll::Pending;
            // SAFETY: `T` is the output type the spawn path erased.
            unsafe { raw.try_read_output(&mut output, &waker) };
            if let Poll::Ready(output) = output {
                // A join from a task on a thread executor returns into
                // its poll cycle, whose next wait is for the event.
                if waited {
                    thread.send_events(EXECUTOR_WAKEUP_EVENT);
                } else {
                    // No wait ran, whose entry would check.
                    Scheduler::check_may_block();
                }
                return output;
            }

            // The task advances only on its executor. One this thread drives
            // itself cannot run while this thread waits here.
            if raw
                .as_ref()
                .get_executor()
                .is_none_or(|executor| executor.is_driven_by_current_thread())
            {
                crate::runtime_error!(RuntimeError::JoinOwnExecutor);
            }

            // `finish` wakes the waker registered by `try_read_output`,
            // which sends `EXECUTOR_WAKEUP_EVENT` to this thread. Events
            // latch, so a finish between the registration and the wait
            // returns immediately.
            let mut context =
                WaitEvents::with_options(EXECUTOR_WAKEUP_EVENT, EventOptions::wait_any());
            let _ = context.wait();
            waited = true;
        }
    }

    /// Take the output if the task has finished, else register `waker` to
    /// be woken when it does. Leaves `raw` in place; [`poll`](Future::poll)
    /// clears it once the value is out.
    pub(crate) fn try_read_output(&self, output: &mut Poll<T>, waker: &Waker) {
        let Some(raw) = self.raw.as_ref() else {
            crate::runtime_error!(RuntimeError::PolledAfterCompletion);
        };
        // SAFETY: `T` is the output type the spawn path erased.
        unsafe { raw.try_read_output(output, waker) }
    }

    #[cfg(test)]
    pub(crate) fn raw_for_test(&self) -> &RawTaskHandle {
        self.raw.as_ref().unwrap()
    }

    /// Whether the task has left `RUNNING`, so that awaiting or joining
    /// this handle completes without blocking. `true` once the output has
    /// been taken. Any context.
    pub fn is_finished(&self) -> bool {
        self.raw.as_ref().is_none_or(|raw| raw.is_finished())
    }
}

impl<T> Unpin for JoinHandle<T> {}

impl<T> Future for JoinHandle<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Self::Output> {
        let mut ret = Poll::Pending;
        self.try_read_output(&mut ret, cx.waker());
        if ret.is_ready() {
            self.get_mut().raw = None;
        }
        ret
    }
}

/// Resolve the task being polled and its executor from the poll
/// [`Context`]. Raises `WrongWaker` unless `cx`'s waker is a running
/// task's ([`RawTask::waker`]) and the calling code is nested in a poll
/// cycle of that task's executor. That cycle alone frees the task's cell,
/// so the cell stays the task's until the caller returns.
pub(crate) fn task_and_executor<'t>(cx: &Context<'_>) -> (Pin<&'t RawTask>, ExecutorHandle) {
    let task: &'t RawTask = RawTask::from_waker(cx.waker());
    let executor = match task.running_executor() {
        Some(executor) if executor.raw().is_polling_here() => executor,
        _ => crate::runtime_error!(RuntimeError::WrongWaker),
    };
    // SAFETY: a pool cell never moves.
    (unsafe { Pin::new_unchecked(task) }, executor)
}

/// Storage a task cell is claimed from: `&'static TaskPool<F, N>`, any
/// free cell of which serves, and [`TaskSlot`], one cell of a
/// [`TaskSet`].
pub trait TaskAlloc: Sized {
    type Future: Future + 'static;

    /// Claim a cell. `None` while none is free. Any context.
    fn alloc(self) -> Option<TaskBuilder<Self::Future>>;

    /// Claim a cell and build `future` into it. `None` while none is
    /// free, in which case `future` is not called. Any context.
    fn attach(self, future: impl FnOnce() -> Self::Future) -> Option<TaskHandle<Self::Future>> {
        self.alloc().map(|builder| builder.attach(future))
    }
}

/// Build the future `future` returns in a cell claimed from `tasks` and
/// spawn it onto the current context's executor, [`LocalExecutor`]. The
/// future stays in the calling context. `Err(())` when `tasks` has no
/// free cell, in which case `future` is not called. Panics when the
/// calling context has no executor.
pub fn spawn<T: TaskAlloc>(
    tasks: T,
    future: impl FnOnce() -> T::Future,
) -> Result<JoinHandle<<T::Future as Future>::Output>, ()> {
    match tasks.attach(future) {
        Some(task_handle) => Ok(LocalExecutor::spawn(task_handle)),
        None => Err(()),
    }
}

/// Build the future `future` returns in a cell claimed from `tasks`, run
/// it to completion on the current context's executor, [`LocalExecutor`],
/// and return its output. `Err(())` when `tasks` has no free cell, in
/// which case `future` is not called. Panics when the calling context has
/// no executor, or one that does not support `block_on`; see
/// [`LocalExecutor::block_on`].
pub fn block_on<T: TaskAlloc>(
    tasks: T,
    future: impl FnOnce() -> T::Future,
) -> Result<<T::Future as Future>::Output, ()> {
    match tasks.attach(future) {
        Some(task_handle) => Ok(LocalExecutor::block_on(task_handle)),
        None => Err(()),
    }
}
