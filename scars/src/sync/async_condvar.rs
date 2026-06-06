//! Async condition variable for tasks on a single executor.
//!
//! Pairs with [`AsyncMutex`](crate::sync::async_mutex). Waking is tracked by
//! a generation counter: `notify_one`/`notify_all` bump the generation and
//! wake the executor, and every parked waiter re-checks. `notify_one`
//! therefore wakes *all* current waiters, which re-evaluate their predicate
//! and re-wait if it still holds; use [`wait_while`](AsyncCondvar::wait_while)
//! to loop on the predicate.
//!
//! The condvar binds to the executor of its first waiter or notifier, for
//! the rest of the program; a wait or notification from any other executor
//! raises `RuntimeError::WrongExecutor`.
//!
//! Like [`AsyncMutex`](crate::sync::async_mutex), it is a plain `static`.

use crate::runtime_error;
use crate::sync::async_mutex::AsyncMutexGuard;
use crate::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use crate::task::{ExecutorHandle, LocalExecutor, task_and_executor};
use core::future::poll_fn;
use core::task::Poll;

pub struct AsyncCondvar {
    /// Null while unbound, else the bound executor's identity. Written
    /// once, by the compare-exchange of the first wait or notification.
    executor: AtomicPtr<()>,
    /// Bumped by every notification. `Relaxed`: the notification's event
    /// send, which the executor's poll cycle receives, orders the bump
    /// before a waiter's re-poll.
    generation: AtomicU32,
}

impl AsyncCondvar {
    pub const fn new() -> AsyncCondvar {
        AsyncCondvar {
            executor: AtomicPtr::new(core::ptr::null_mut()),
            generation: AtomicU32::new(0),
        }
    }

    /// Release `guard`, park until notified, then re-acquire and return the
    /// guard. May wake spuriously; callers should re-check a predicate (see
    /// [`wait_while`](Self::wait_while)).
    ///
    /// Binds to the guard's executor while unbound. Raises
    /// [`WrongExecutor`](crate::kernel::RuntimeError::WrongExecutor) if the
    /// condvar is bound to a different executor.
    pub async fn wait<'a, T>(&self, guard: AsyncMutexGuard<'a, T>) -> AsyncMutexGuard<'a, T> {
        let mutex = guard.mutex;
        self.admit(guard.executor);
        let observed = self.generation.load(Ordering::Relaxed);
        // Releasing the guard wakes the executor so mutex waiters re-poll.
        drop(guard);

        poll_fn(|cx| {
            let (task, executor) = task_and_executor(cx);
            if self.generation.load(Ordering::Relaxed) != observed {
                Poll::Ready(())
            } else {
                executor.resume_task(task);
                Poll::Pending
            }
        })
        .await;

        mutex.lock().await
    }

    /// Wait until `condition` is false, re-checking after each notification.
    pub async fn wait_while<'a, T, F>(
        &self,
        mut guard: AsyncMutexGuard<'a, T>,
        mut condition: F,
    ) -> AsyncMutexGuard<'a, T>
    where
        F: FnMut(&mut T) -> bool,
    {
        while condition(&mut *guard) {
            guard = self.wait(guard).await;
        }
        guard
    }

    /// Wake waiters. With a generation counter this wakes all parked waiters,
    /// which then re-check their predicate; see the module note. Binds to
    /// the calling context's executor while unbound.
    ///
    /// Raises [`WrongExecutor`](crate::kernel::RuntimeError::WrongExecutor)
    /// if the condvar is bound to a different executor.
    pub fn notify_one(&self) {
        self.bump();
    }

    pub fn notify_all(&self) {
        self.bump();
    }

    fn bump(&self) {
        let executor = *LocalExecutor::get();
        self.admit(executor);
        self.generation.fetch_add(1, Ordering::Relaxed);
        executor.notify();
    }

    /// Bind to `executor` while unbound. Raises `WrongExecutor` if bound
    /// to a different executor. `Relaxed`: the word identifies an executor
    /// and orders no other access.
    fn admit(&self, executor: ExecutorHandle) {
        let id = executor.executor_ptr() as *mut ();
        let bound = match self.executor.compare_exchange(
            core::ptr::null_mut(),
            id,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => true,
            Err(bound) => bound == id,
        };
        if !bound {
            runtime_error!(RuntimeError::WrongExecutor);
        }
    }
}

impl Default for AsyncCondvar {
    fn default() -> AsyncCondvar {
        AsyncCondvar::new()
    }
}
