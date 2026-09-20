use super::LocalStorage;
use crate::Priority;
use crate::task::executor::BlockOnError;
use crate::task::{ExecutorHandle, JoinHandle, RawTask, TaskHandle};
use crate::time::Instant;
use core::future::Future;
use core::pin::Pin;
use core::task::Poll;

pub struct LocalExecutor;

impl LocalExecutor {
    pub fn is_available() -> bool {
        LocalStorage::contains::<ExecutorHandle>()
    }

    pub fn get() -> &'static ExecutorHandle {
        let p = LocalStorage::as_ptr::<ExecutorHandle>()
            .expect("no executor published in this context");
        // SAFETY: `ExecutorHandle` is a small `Copy` value that the
        // codebase only ever reads — there are no `with_mut::<ExecutorHandle>`
        // / `set::<ExecutorHandle>` paths. Returning `&'static` here is the
        // long-standing contract of `LocalExecutor::get()`.
        unsafe { &*p }
    }

    pub fn task_sleep_until(task: Pin<&RawTask>, deadline: Instant) {
        LocalStorage::with::<ExecutorHandle, _>(|executor| {
            let raw = unsafe { &*executor.raw() };
            raw.task_sleep_until(task, deadline);
        })
        .expect("no executor published in this context");
    }

    /// Spawn a task onto the current context's executor. Same context by
    /// construction, so the future need not be `Send`.
    pub fn spawn<F: Future>(task_handle: TaskHandle<F>) -> JoinHandle<F::Output> {
        // SAFETY: the handle in a context's storage is the executor that
        // runs in that context. `LocalStorage::head` is `pub(crate)`, so
        // user code publishes only into the current context; a
        // `ThreadExecutorBuilder` is `!Send`, so only its thread publishes
        // it; an event-handler executor publishes into its own storage or
        // shares it through `SharedStorageProvider<PRIO, CORE>`, which
        // admits only handlers at its priority on its core, and those
        // never run interleaved with it. `spawn_local` also installs the
        // executor on the task before queueing it, which going through
        // `RawExecutor` directly would skip.
        LocalStorage::with::<ExecutorHandle, _>(|executor| unsafe {
            executor.spawn_local(task_handle)
        })
        .expect("no executor published in this context")
    }

    pub fn priority() -> Priority {
        LocalStorage::with::<ExecutorHandle, _>(|e| e.priority())
            .expect("no executor published in this context")
    }

    /// Drive `task_handle` to completion on the current context's executor
    /// and take its output. The task lives in a pool cell, so a `Waker` clone
    /// that outlives it resolves to a cell that reports the task as gone.
    pub fn block_on<F: Future>(task_handle: TaskHandle<F>) -> F::Output {
        // The handle is needed across `block_on` and the output read below —
        // too interleaved for a single closure. Use the raw-pointer escape;
        // same justification as `LocalExecutor::get()`.
        let executor: &'static ExecutorHandle = unsafe {
            &*LocalStorage::as_ptr::<ExecutorHandle>()
                .expect("no executor published in this context")
        };

        if let Err(BlockOnError::NotSupported) = executor.block_on(task_handle.as_raw()) {
            panic!("block_on() is not supported in this context")
        }

        let mut output = Poll::Pending;
        task_handle.try_read_output(&mut output, core::task::Waker::noop());
        let output = match output {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("Task was not ready after block_on"),
        };

        // Dropping the handle hands the empty cell to the executor; drive
        // one poll cycle so it is unlinked and recycled.
        drop(task_handle);
        let _ = unsafe { &*executor.raw() }.poll();
        output
    }
}
