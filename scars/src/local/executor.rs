use crate::Priority;
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::task::executor::BlockOnError;
use crate::task::{ExecutorHandle, JoinHandle, RawTask, TaskHandle};
use crate::time::Instant;
use core::future::Future;
use core::marker::PhantomData;
use core::ops::Deref;
use core::pin::Pin;
use core::task::Poll;

/// The executor of the calling context: one that polls in that context,
/// or runs at its priority on its core and so never interleaves with it.
/// [`LocalExecutor::borrow`] alone builds one, from the context's
/// control block. Not `Clone`, and `!Send` and `!Sync`: safe code neither
/// forges it nor carries it to another context. Derefs to the executor's
/// [`ExecutorHandle`].
pub struct LocalExecutorHandle {
    handle: ExecutorHandle,
    _not_send_sync: PhantomData<*const ()>,
}

impl LocalExecutorHandle {
    /// The local handle of `handle`'s executor.
    ///
    /// # Safety
    /// `handle`'s executor polls in the calling context, or runs at its
    /// priority on its core, so that the two never interleave.
    unsafe fn new(handle: ExecutorHandle) -> Self {
        LocalExecutorHandle {
            handle,
            _not_send_sync: PhantomData,
        }
    }

    /// A copy of the executor's handle, for spawns and notifications from
    /// other contexts.
    pub fn handle(&self) -> ExecutorHandle {
        self.handle
    }

    /// Spawn a task onto this executor. The future need not be `Send`:
    /// the executor polls in the calling context, or never interleaves
    /// with it.
    pub fn spawn<F: Future>(&self, task_handle: TaskHandle<F>) -> JoinHandle<F::Output> {
        // SAFETY: `new`'s contract holds for the context that built this
        // handle, and the handle is neither copied nor sent, so the
        // calling context is that one. `spawn_local` also installs the
        // executor on the task before queueing it.
        unsafe { self.handle.spawn_local(task_handle) }
    }
}

impl Deref for LocalExecutorHandle {
    type Target = ExecutorHandle;

    fn deref(&self) -> &ExecutorHandle {
        &self.handle
    }
}

/// The executor of the running context. A thread resolves the
/// [`ThreadExecutor`](crate::task::ThreadExecutor) it claimed; an
/// [`EventHandlerExecutor`](crate::task::EventHandlerExecutor)'s handler,
/// and so its tasks, resolve that executor; an interrupt handler, an
/// event handler or a timer set resolves the event handler executor its
/// builder's `with_executor` named.
pub struct LocalExecutor;

impl LocalExecutor {
    /// The executor of the calling context, if it has one.
    fn current() -> Option<LocalExecutorHandle> {
        let executor = match Scheduler::current_execution_context() {
            ExecutionContext::Interrupt(interrupt) => interrupt.get_ref().current_executor(),
            ExecutionContext::Thread(thread) => thread.get_ref().executor(),
        }?;
        // SAFETY: a context's executor field holds an executor that polls
        // in that context or runs at its priority on its core: the
        // `set_executor` contract of each control block.
        Some(unsafe { LocalExecutorHandle::new(executor) })
    }

    /// Whether the calling context has an executor.
    pub fn is_available() -> bool {
        Self::current().is_some()
    }

    /// The executor of the calling context. Panics when the context has
    /// none.
    pub fn borrow() -> LocalExecutorHandle {
        match Self::current() {
            Some(executor) => executor,
            None => crate::runtime_error!(RuntimeError::NoExecutor),
        }
    }

    /// Park `task` on the sleep queue of the calling context's executor
    /// until `deadline`; see `RawExecutor::task_sleep_until`. `task` must
    /// belong to that executor. Panics when the context has no executor.
    #[allow(dead_code)]
    pub(crate) fn task_sleep_until(task: Pin<&RawTask>, deadline: Instant) {
        Self::borrow().raw().task_sleep_until(task, deadline);
    }

    /// Spawn a task onto the current context's executor; see
    /// [`LocalExecutorHandle::spawn`]. Panics when the context has no
    /// executor.
    pub fn spawn<F: Future>(task_handle: TaskHandle<F>) -> JoinHandle<F::Output> {
        Self::borrow().spawn(task_handle)
    }

    /// The priority of the current context's executor. Panics when the
    /// context has no executor.
    pub fn priority() -> Priority {
        Self::borrow().priority()
    }

    /// Drive `task_handle` to completion on the current context's executor
    /// and take its output. The task lives in a pool cell, so a `Waker` clone
    /// that outlives it resolves to a cell that reports the task as gone.
    /// Panics when the context has no executor, or one that does not
    /// support `block_on`. Raises `BlockedUnderLock` as
    /// [`ThreadExecutorHandle::block_on`](crate::task::ThreadExecutorHandle::block_on)
    /// does.
    pub fn block_on<F: Future>(task_handle: TaskHandle<F>) -> F::Output {
        let executor = Self::borrow();

        if let Err(BlockOnError::NotSupported) = executor.block_on(task_handle.as_raw()) {
            crate::runtime_error!(RuntimeError::NotInThread);
        }

        let mut output = Poll::Pending;
        task_handle.try_read_output(&mut output, core::task::Waker::noop());
        let output = match output {
            Poll::Ready(output) => output,
            Poll::Pending => kernel_panic(&KernelPanic::BlockOnIncomplete),
        };

        // Dropping the handle hands the empty cell to the executor; drive
        // one poll cycle so it is unlinked and recycled. The executor is a
        // thread executor, which supports `block_on`: the cycle checks the
        // thread as its own cycles do.
        drop(task_handle);
        let _ = executor.raw().poll();
        #[cfg(feature = "multithreading")]
        Scheduler::check_may_block();
        output
    }
}

/// Code outside the crate does not reach `LocalExecutor::task_sleep_until`.
///
/// ```compile_fail,E0624
/// #![no_std]
///
/// use core::future::Future;
/// use scars::task::{LocalExecutor, TaskHandle};
/// use scars::time::Instant;
///
/// fn park<F: Future>(task: &TaskHandle<F>) {
///     LocalExecutor::task_sleep_until(task.as_ref(), Instant::now());
/// }
/// ```
#[cfg(doctest)]
struct TaskSleepUntilCrateOnly;
