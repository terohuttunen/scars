use super::{LocalRef, LocalStorage};
use crate::Priority;
use crate::task::executor::BlockOnError;
use crate::task::{ExecutorHandle, JoinHandle, RawTask, TaskHandle};
use crate::time::Instant;
use core::future::Future;
use core::marker::PhantomData;
use core::ops::Deref;
use core::pin::Pin;
use core::task::Poll;

/// The executor that polls in the context whose local storage holds this
/// entry, or in the members of its storage group, which run at the
/// executor's priority on its core and never interleave with it. An
/// executor's `publish` alone builds one, into its own context's storage.
/// Not `Clone`, and `!Send` and `!Sync`: safe code neither forges the
/// entry nor carries it to another context. Derefs to the executor's
/// [`ExecutorHandle`].
pub struct LocalExecutorHandle {
    handle: ExecutorHandle,
    _not_send_sync: PhantomData<*const ()>,
}

impl LocalExecutorHandle {
    /// The entry for `handle`'s executor.
    ///
    /// # Safety
    /// The entry is published only into the storage of the context that
    /// polls `handle`'s executor, or of its storage group.
    pub(crate) unsafe fn new(handle: ExecutorHandle) -> Self {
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
    /// the executor polls in the calling context.
    pub fn spawn<F: Future>(&self, task_handle: TaskHandle<F>) -> JoinHandle<F::Output> {
        // SAFETY: this entry is reached from the context that polls its
        // executor or from a member of that context's storage group, which
        // runs at the executor's priority on its core and never interleaves
        // with it: `new`'s callers publish it nowhere else, and the entry is
        // neither copied nor sent. `spawn_local` also installs the executor
        // on the task before queueing it.
        unsafe { self.handle.spawn_local(task_handle) }
    }
}

impl Deref for LocalExecutorHandle {
    type Target = ExecutorHandle;

    fn deref(&self) -> &ExecutorHandle {
        &self.handle
    }
}

pub struct LocalExecutor;

impl LocalExecutor {
    /// Whether the calling context has an executor published.
    pub fn is_available() -> bool {
        LocalStorage::contains::<LocalExecutorHandle>()
    }

    /// The executor published in the calling context's storage, borrowed
    /// for as long as the returned guard lives: a `set`, `replace`,
    /// `with_mut` or `remove` of the entry meanwhile panics. Panics when
    /// the context has no executor published.
    pub fn borrow() -> LocalRef<'static, LocalExecutorHandle> {
        LocalStorage::borrow::<LocalExecutorHandle>()
            .expect("no executor published in this context")
    }

    /// Park `task` on the sleep queue of the calling context's executor
    /// until `deadline`; see `RawExecutor::task_sleep_until`. `task` must
    /// belong to that executor. Panics when the context has no executor
    /// published.
    #[allow(dead_code)]
    pub(crate) fn task_sleep_until(task: Pin<&RawTask>, deadline: Instant) {
        Self::borrow().raw().task_sleep_until(task, deadline);
    }

    /// Spawn a task onto the current context's executor; see
    /// [`LocalExecutorHandle::spawn`].
    pub fn spawn<F: Future>(task_handle: TaskHandle<F>) -> JoinHandle<F::Output> {
        Self::borrow().spawn(task_handle)
    }

    pub fn priority() -> Priority {
        Self::borrow().priority()
    }

    /// Drive `task_handle` to completion on the current context's executor
    /// and take its output. The task lives in a pool cell, so a `Waker` clone
    /// that outlives it resolves to a cell that reports the task as gone.
    pub fn block_on<F: Future>(task_handle: TaskHandle<F>) -> F::Output {
        // The guard spans the drive and the recycling poll; the tasks the
        // drive polls share its borrow.
        let executor = Self::borrow();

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
        let _ = executor.raw().poll();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalCell;
    use crate::task::executor::{ExecutorVTable, RawExecutor};
    use static_cell::ConstStaticCell;

    /// An executor that is published and never polled.
    struct Unpolled {
        raw: RawExecutor,
    }

    impl Unpolled {
        const fn new() -> Unpolled {
            Unpolled {
                raw: RawExecutor::new(&Self::EXECUTOR_VTABLE),
            }
        }

        /// Take the executor out of `cell` and bind its queues to it.
        fn claim(cell: &'static ConstStaticCell<Unpolled>) -> &'static Unpolled {
            let this: *mut Unpolled = cell.take();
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
            // SAFETY: the test reaches the executor through `claim`, which
            // binds `raw`.
            unsafe { ExecutorHandle::from_raw(&self.raw) }
        }
    }

    /// [`ExecutorVTable`] for an executor with no tasks: every entry
    /// ignores its owner.
    impl Unpolled {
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

        fn vt_is_driven_by_current_thread(_owner: *const ()) -> bool {
            true
        }

        fn vt_resume_task(_owner: *const (), _task: Pin<&RawTask>) {}
    }

    // SAFETY: the unit tests are single-threaded, and the executor is
    // never polled.
    unsafe impl Send for Unpolled {}
    unsafe impl Sync for Unpolled {}

    /// `borrow` reads the published handle, and the guard's drop releases
    /// the entry: a `set` after it succeeds, and the next `borrow` reads the
    /// new handle.
    #[test_case]
    fn borrow_releases_the_handle_on_drop() {
        static FIRST: ConstStaticCell<Unpolled> = ConstStaticCell::new(Unpolled::new());
        static SECOND: ConstStaticCell<Unpolled> = ConstStaticCell::new(Unpolled::new());
        static HANDLE: LocalCell<LocalExecutorHandle> = LocalCell::new();
        let first = Unpolled::claim(&FIRST);
        let second = Unpolled::claim(&SECOND);

        // The harness's own executor, when the test context has one.
        let harness = LocalStorage::remove::<LocalExecutorHandle>();

        // SAFETY: the test reads the entries' `raw` alone and spawns
        // nothing through them.
        let (first_entry, second_entry) = unsafe {
            (
                LocalExecutorHandle::new(first.handle()),
                LocalExecutorHandle::new(second.handle()),
            )
        };
        LocalStorage::put_init(&HANDLE, first_entry);
        let read_first = core::ptr::eq(LocalExecutor::borrow().raw(), &first.raw);
        let set = LocalStorage::set(second_entry).is_ok();
        let read_second = core::ptr::eq(LocalExecutor::borrow().raw(), &second.raw);

        let _ = LocalStorage::remove::<LocalExecutorHandle>();
        if let Some(harness) = harness {
            LocalStorage::put(harness);
        }
        assert!(read_first);
        assert!(set);
        assert!(read_second);
    }
}
