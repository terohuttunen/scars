//! Static task storage.
//!
//! A [`TaskPool`] holds `N` cells for tasks running futures of one type.
//! A cell is claimed by [`alloc`](TaskPool::alloc), filled by
//! [`TaskBuilder::attach`], and returned to the pool by the executor once
//! the task is finished and its handle dropped, or by the handle's drop
//! when the task was never spawned.

use super::{Task, TaskAlloc, TaskHandle};

use core::cell::UnsafeCell;
use core::future::Future;
use core::ptr::NonNull;

/// Static storage for `N` tasks running futures of type `F`.
///
/// A task belongs to one executor for its whole life. Its future is built
/// in whatever context calls [`attach`](TaskBuilder::attach), moved once to
/// the executor at spawn while still unpolled, and from then on polled and
/// dropped only there. A spawn through the current context's own executor
/// ([`LocalExecutor::spawn`], [`ThreadExecutor::spawn`],
/// [`spawn`](crate::task::spawn)) stays in one context and takes any `F`;
/// a spawn through a handle usable from elsewhere ([`ExecutorHandle::spawn`],
/// [`EventHandlerExecutorHandle::spawn`]) may cross contexts and requires
/// `F: Send`. Values a future acquires inside a poll, such as a lock guard
/// held across an `.await`, are the executor's own and never move, so a
/// future is `!Send` only for what it captures before spawn.
///
/// [`LocalExecutor::spawn`]: crate::local::LocalExecutor::spawn
/// [`ThreadExecutor::spawn`]: crate::task::ThreadExecutor::spawn
/// [`ExecutorHandle::spawn`]: crate::task::ExecutorHandle::spawn
/// [`EventHandlerExecutorHandle::spawn`]: crate::task::EventHandlerExecutorHandle::spawn
pub struct TaskPool<F: Future, const N: usize> {
    task_cells: [UnsafeCell<Task<F>>; N],
}

impl<F: Future, const N: usize> TaskPool<F, N> {
    const TASK_CELL_INITIALIZER: UnsafeCell<Task<F>> = UnsafeCell::new(Task::INITIALIZER);
    pub const fn new() -> TaskPool<F, N> {
        TaskPool {
            task_cells: [Self::TASK_CELL_INITIALIZER; N],
        }
    }

    /// Claim a free cell. `None` when every cell is in use. Any context;
    /// O(N) in the pool size.
    pub fn alloc(&'static self) -> Option<TaskBuilder<F>> {
        self.task_cells
            .iter()
            .find_map(|task_cell| {
                let task = NonNull::from(task_cell).cast::<Task<F>>();
                // SAFETY: `task` is a pool cell. The cells walked may hold
                // tasks that an executor is polling; `claim` reads only the
                // state word.
                unsafe { Task::claim(task.as_ptr()) }.then_some(task)
            })
            // SAFETY: `claim` succeeded, so this context holds the claim
            // on `task`.
            .map(|task| unsafe { TaskBuilder::new(task) })
    }
}

// SAFETY: a pool is shared between the contexts that allocate from it and
// the executor that polls its cells. Access to a cell is serialized by its
// state word: `claim` takes it, and the executor and the handle each touch
// it only in the lifecycles that grant them access. The future crosses
// contexts only through the spawns that require `F: Send`; the others keep
// it in the context that built it.
unsafe impl<F: Future, const N: usize> Sync for TaskPool<F, N> {}

impl<F: Future, const N: usize> TaskAlloc for &'static TaskPool<F, N> {
    type Future = F;

    fn alloc(self) -> Option<TaskBuilder<F>> {
        TaskPool::alloc(self)
    }
}

/// A claimed cell awaiting its future.
#[must_use = "a claimed cell holds no task until `attach`"]
pub struct TaskBuilder<F: Future + 'static> {
    /// The claimed cell. A pointer: stale wakers may read the cell's
    /// control block at any time, so no reference into the cell is held.
    /// `attach` hands the claim to the task's handle; a builder dropped
    /// without `attach` gives the cell back.
    task: NonNull<Task<F>>,
}

impl<F: Future> TaskBuilder<F> {
    /// Wrap the claim on `task`.
    ///
    /// # Safety
    /// `task` must point at a task cell the caller holds the claim on. The
    /// builder takes the claim over: `attach` fills the cell, and a drop
    /// without `attach` gives it back.
    pub(super) unsafe fn new(task: NonNull<Task<F>>) -> TaskBuilder<F> {
        TaskBuilder { task }
    }

    /// Build the future into the claimed cell and return its handle. The
    /// handle carries the future type; see [`TaskPool`] for which spawns
    /// require `F: Send`.
    pub fn attach<C: FnOnce() -> F>(self, future: C) -> TaskHandle<F> {
        let future = future();
        // The handle takes the claim over, so the builder's drop, which
        // gives the cell back, does not run.
        let task = core::mem::ManuallyDrop::new(self).task;
        // SAFETY: `task` is the pool cell this builder holds the claim on.
        unsafe { Task::init(task.as_ptr(), future) }
    }
}

impl<F: Future> Drop for TaskBuilder<F> {
    fn drop(&mut self) {
        // SAFETY: `task` is the pool cell this builder holds the claim on.
        unsafe { Task::unclaim(self.task.as_ptr()) };
    }
}
