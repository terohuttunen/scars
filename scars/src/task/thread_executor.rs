//! Executor polled by a thread.
//!
//! A [`ThreadExecutor`] is a static claimed by the thread that polls it:
//! [`init`](ThreadExecutor::init) binds it to the calling thread, and the
//! builder and handle it yields are `!Send`, so they stay there. The
//! thread drives it through [`block_on`](ThreadExecutorHandle::block_on),
//! which runs poll cycles and waits for `EXECUTOR_WAKEUP_EVENT` between
//! them. Wakes from other contexts reach the executor as that event.
//!
//! ```rust,ignore
//! static EXECUTOR: ThreadExecutor = ThreadExecutor::new();
//!
//! // In the polling thread:
//! let executor = EXECUTOR.init().publish().build();
//! let output = executor.block_on(POOL.alloc().unwrap().attach(|| work()));
//! ```

use super::JoinHandle;
use super::executor::{BlockOnError, Executor, ExecutorHandle, RawExecutor};
use super::raw_task::{RawTask, RawTaskHandle, TaskHandle};
use crate::Priority;
use crate::events::{EXECUTOR_WAKEUP_EVENT, EventOptions, WaitEvents};
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::local::{LocalCell, LocalStorage, Publish, PublishCtx, PublishError};
use crate::thread::ThreadRef;
use crate::time::Instant;
use core::future::Future;
use core::marker::PhantomData;
use core::pin::Pin;
use core::task::Poll;
use static_cell::ConstStaticCell;

pub struct RawThreadExecutor {
    /// The queues. The ready, sleep and finished lists are `thread`'s
    /// alone.
    raw: RawExecutor,
    /// The thread that polls the executor and receives its wakeups; set
    /// by `init`.
    thread: ThreadRef,
    /// Cell used by [`Publish`] to install this executor's handle into
    /// a thread's local-storage namespace.
    handle_cell: LocalCell<ExecutorHandle>,
}

#[allow(dead_code)]
impl RawThreadExecutor {
    pub const fn new() -> Self {
        Self {
            raw: RawExecutor::new(),
            thread: ThreadRef::dangling(),
            handle_cell: LocalCell::new(),
        }
    }

    /// Bind the executor to `thread`.
    ///
    /// # Safety
    /// `thread` must be the thread that polls the executor.
    unsafe fn init(&mut self, thread: ThreadRef) {
        self.thread = thread;
    }

    /// Install this executor on the task and queue it for the next poll
    /// cycle, waking `thread`.
    fn spawn(&'static self, task_handle: &RawTaskHandle) {
        task_handle.as_ref().set_executor(self.handle());
        self.resume_task(task_handle.as_ref());
    }

    /// Drive `task_handle` to completion on the owning thread. Runs poll
    /// cycles until the task finishes, waiting for `EXECUTOR_WAKEUP_EVENT`
    /// or the earliest sleep deadline between them.
    ///
    /// The queues are the owning thread's alone, and `notify` targets that
    /// thread. Raises
    /// [`RuntimeError::ExecutorOwnerViolation`](crate::kernel::RuntimeError::ExecutorOwnerViolation)
    /// from another thread and
    /// [`RuntimeError::InterruptHandlerViolation`](crate::kernel::RuntimeError::InterruptHandlerViolation)
    /// from an interrupt handler.
    fn block_on(&'static self, task_handle: &RawTaskHandle) {
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(thread) if self.owns(thread) => {}
            ExecutionContext::Thread(_) => {
                crate::runtime_error!(RuntimeError::ExecutorOwnerViolation);
            }
            ExecutionContext::Interrupt(_) => {
                crate::runtime_error!(RuntimeError::InterruptHandlerViolation);
            }
        }

        task_handle.as_ref().set_executor(self.handle());
        // `RawExecutor::resume_task` sends no event: the first poll cycle
        // drains the pending-ready queue.
        self.raw.resume_task(task_handle.as_ref());

        loop {
            let poll_result = self.raw.poll();

            if task_handle.is_finished() {
                break;
            }

            let mut context =
                WaitEvents::with_options(EXECUTOR_WAKEUP_EVENT, EventOptions::wait_any());

            if let Some(deadline) = poll_result.deadline_opt {
                let _ = context.wait_until(deadline);
            } else {
                let _ = context.wait();
            }
        }
    }

    /// Whether `thread` is the one that drives this executor.
    fn owns(&self, thread: Pin<&'static crate::thread::RawThread>) -> bool {
        ThreadRef::new(thread.get_ref()) == self.thread
    }

    /// Queue `task` for the next poll cycle and wake `thread`. Any context.
    fn resume_task(&'static self, task: Pin<&RawTask>) {
        self.raw.resume_task(task);
        self.thread.send_events(EXECUTOR_WAKEUP_EVENT);
    }

    /// Park `task` until `deadline`; see [`RawExecutor::task_sleep_until`].
    fn task_sleep_until(&'static self, task: Pin<&RawTask>, deadline: Instant) {
        self.raw.task_sleep_until(task, deadline);
    }

    /// Drain the pending-ready queue, waking `thread` if a task became
    /// ready and `notify_executor` is set.
    fn resume_pending_tasks(&'static self, notify_executor: bool) {
        let task_became_ready = self.raw.resume_pending_tasks();
        if task_became_ready & notify_executor {
            self.thread.send_events(EXECUTOR_WAKEUP_EVENT);
        }
    }

    pub fn priority(&self) -> Priority {
        self.thread.base_priority()
    }

    pub fn as_raw(&'static self) -> &'static RawExecutor {
        &self.raw
    }
}

impl Executor for RawThreadExecutor {
    fn raw(&'static self) -> *const RawExecutor {
        &self.raw
    }
    fn notify(&'static self) {
        self.thread.send_events(EXECUTOR_WAKEUP_EVENT);
    }
    fn priority(&self) -> Priority {
        self.thread.base_priority()
    }
    fn is_driven_by_current_thread(&'static self) -> bool {
        matches!(
            Scheduler::current_execution_context(),
            ExecutionContext::Thread(thread) if self.owns(thread)
        )
    }
    fn block_on(&'static self, task: &RawTaskHandle) -> Result<(), BlockOnError> {
        Self::block_on(self, task);
        Ok(())
    }
    fn resume_task(&'static self, task: Pin<&RawTask>) {
        Self::resume_task(self, task);
    }
}

// SAFETY: the executor lives in a static cell and is mutated by `init`
// alone before a handle exists; after that only from its thread, apart
// from the atomic pending-ready queue and the thread's event word.
unsafe impl Send for RawThreadExecutor {}
unsafe impl Sync for RawThreadExecutor {}

impl Publish for RawThreadExecutor {
    fn try_publish_to(&'static self, ctx: &mut PublishCtx<'_>) -> Result<(), PublishError> {
        ctx.put_init(&self.handle_cell, |_| self.handle())?;
        Ok(())
    }
}

/// Executor polled by the thread that claims it.
pub struct ThreadExecutor {
    raw: ConstStaticCell<RawThreadExecutor>,
}

impl ThreadExecutor {
    pub const fn new() -> ThreadExecutor {
        ThreadExecutor {
            raw: ConstStaticCell::new(RawThreadExecutor::new()),
        }
    }

    /// Claim the executor for the calling thread, which is the thread
    /// that polls it, and return its builder. Thread context only; panics
    /// from an interrupt handler and on a second call.
    pub fn init(&'static self) -> ThreadExecutorBuilder {
        // SAFETY: `ThreadRef::current` states no contract. It panics
        // outside a thread.
        let thread = unsafe { ThreadRef::current() };
        let raw = self.raw.take();
        // SAFETY: the builder and the handle stay on `thread`, which
        // polls the executor.
        unsafe { raw.init(thread) };
        ThreadExecutorBuilder {
            raw,
            _phantom: PhantomData,
        }
    }
}

/// Configures a [`ThreadExecutor`] between `init` and `build`. `!Send`:
/// stays on the thread that claimed the executor.
#[must_use = "a claimed executor is reached through the handle `build` returns"]
pub struct ThreadExecutorBuilder {
    raw: &'static RawThreadExecutor,
    _phantom: PhantomData<*const ()>,
}

impl ThreadExecutorBuilder {
    /// Publish the executor's handle into the owning thread's namespace,
    /// where the thread finds it through
    /// [`LocalExecutor`](crate::local::LocalExecutor).
    pub fn publish(self) -> Self {
        LocalStorage::publish(self.raw);
        self
    }

    /// Return the executor's handle.
    pub fn build(self) -> ThreadExecutorHandle {
        ThreadExecutorHandle {
            raw: self.raw,
            _phantom: PhantomData,
        }
    }
}

/// Owner of a built [`ThreadExecutor`]. `!Send` and `!Sync`: stays on
/// the thread that polls the executor.
pub struct ThreadExecutorHandle {
    raw: &'static RawThreadExecutor,
    _phantom: PhantomData<*const ()>,
}

impl ThreadExecutorHandle {
    /// Spawn a task onto this executor. The caller is the owning thread, so
    /// the future stays in its context.
    pub fn spawn<F: Future>(&self, task_handle: TaskHandle<F>) -> JoinHandle<F::Output> {
        self.raw.spawn(task_handle.as_raw());
        JoinHandle::new(task_handle.into_raw())
    }

    /// Drive `task_handle` to completion and return its output. Blocks the
    /// owning thread between poll cycles. Raises
    /// [`RuntimeError::ExecutorOwnerViolation`](crate::kernel::RuntimeError::ExecutorOwnerViolation)
    /// from another thread and
    /// [`RuntimeError::InterruptHandlerViolation`](crate::kernel::RuntimeError::InterruptHandlerViolation)
    /// from an interrupt handler.
    pub fn block_on<F: Future>(&self, task_handle: TaskHandle<F>) -> F::Output {
        let mut output = Poll::Pending;
        self.raw.block_on(task_handle.as_raw());
        task_handle.try_read_output(&mut output, core::task::Waker::noop());
        let output = match output {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("Task was not ready after block_on"),
        };
        // Dropping the handle hands the emptied cell to the executor; one
        // poll cycle unlinks and recycles it.
        drop(task_handle);
        let _ = self.raw.as_raw().poll();
        output
    }

    /// Erased handle to the executor.
    pub fn handle(&self) -> ExecutorHandle {
        self.raw.handle()
    }

    /// The owning thread's base priority.
    pub fn priority(&self) -> Priority {
        self.raw.priority()
    }
}
