use super::{LocalRef, LocalStorage};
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

    /// The executor published in the calling context's storage, borrowed
    /// for as long as the returned guard lives: a `set`, `replace`,
    /// `with_mut` or `remove` of the handle meanwhile panics. Panics when
    /// the context has no executor published.
    pub fn borrow() -> LocalRef<'static, ExecutorHandle> {
        LocalStorage::borrow::<ExecutorHandle>().expect("no executor published in this context")
    }

    pub fn task_sleep_until(task: Pin<&RawTask>, deadline: Instant) {
        LocalStorage::with::<ExecutorHandle, _>(|executor| {
            executor.raw().task_sleep_until(task, deadline);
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
            ExecutorHandle::from_raw(&self.raw)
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
        static HANDLE: LocalCell<ExecutorHandle> = LocalCell::new();
        let first = Unpolled::claim(&FIRST);
        let second = Unpolled::claim(&SECOND);

        // The harness's own executor, when the test context has one.
        let harness = LocalStorage::remove::<ExecutorHandle>();

        LocalStorage::put_init(&HANDLE, first.handle());
        let read_first = core::ptr::eq(LocalExecutor::borrow().raw(), &first.raw);
        let set = LocalStorage::set(second.handle()).is_ok();
        let read_second = core::ptr::eq(LocalExecutor::borrow().raw(), &second.raw);

        let _ = LocalStorage::remove::<ExecutorHandle>();
        if let Some(harness) = harness {
            LocalStorage::put(harness);
        }
        assert!(read_first);
        assert!(set);
        assert!(read_second);
    }
}
