//! Async condition variable for tasks on a single executor.
//!
//! Pairs with [`AsyncMutex`](crate::sync::async_mutex). Waking is tracked by
//! a generation counter: `notify_one`/`notify_all` bump the generation and
//! wake the executor, and every parked waiter re-checks. `notify_one`
//! therefore wakes *all* current waiters, which re-evaluate their predicate
//! and re-wait if it still holds; use [`wait_while`](AsyncCondvar::wait_while)
//! to loop on the predicate.
//!
//! The condvar binds to the executor of its first waiter, for the rest of
//! the program; a wait from any other executor raises
//! `RuntimeError::WrongExecutor`. A notification from any context wakes the
//! bound executor; one before the first wait has no waiter to wake.
//!
//! Like [`AsyncMutex`](crate::sync::async_mutex), it is a plain `static`.

use crate::runtime_error;
use crate::sync::async_mutex::AsyncMutexGuard;
use crate::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use crate::task::executor::RawExecutor;
use crate::task::{ExecutorHandle, task_and_executor};
use core::future::poll_fn;
use core::task::Poll;

pub struct AsyncCondvar {
    /// Null while unbound, else the bound executor's queues, which
    /// identify it and reach its notification. Written once, by the
    /// compare-exchange of the first wait.
    executor: AtomicPtr<RawExecutor>,
    /// Bumped by every notification. The binding compare-exchange, a
    /// wait's load of the generation it observes, and `bump`'s increment
    /// and load of `executor` are `SeqCst`: a bump the binding wait did not
    /// observe finds the executor bound and notifies it. A waiter's re-poll
    /// reads `Relaxed`: the notification's event send, which the executor's
    /// poll cycle receives, orders the bump before it.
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
    /// condvar is bound to an executor other than the guard's, or other
    /// than the one the waiting task runs on, and
    /// [`ForeignWaker`](crate::kernel::RuntimeError::ForeignWaker) for a
    /// poll with a waker other than a running task's, or outside a poll
    /// cycle of that task's executor.
    pub async fn wait<'a, T>(&self, guard: AsyncMutexGuard<'a, T>) -> AsyncMutexGuard<'a, T> {
        let mutex = guard.mutex;
        self.admit(guard.executor.raw());
        let observed = self.generation.load(Ordering::SeqCst);
        // Releasing the guard wakes the executor so mutex waiters re-poll.
        drop(guard);

        poll_fn(|cx| {
            let (task, executor) = task_and_executor(cx);
            // The task parks on its own executor, which `bump` notifies
            // only when it is the bound one.
            self.admit(executor.raw());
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
    /// which then re-check their predicate; see the module note. Any
    /// context: notifies the executor the condvar is bound to, and before
    /// the first wait, none.
    pub fn notify_one(&self) {
        self.bump();
    }

    pub fn notify_all(&self) {
        self.bump();
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let bound = self.executor.load(Ordering::SeqCst);
        // SAFETY: a non-null `executor` is the `&'static RawExecutor` that
        // `admit` stored.
        if let Some(raw) = unsafe { bound.as_ref() } {
            // SAFETY: `admit` took `raw` from a waiter's handle, whose
            // block is bound.
            unsafe { ExecutorHandle::from_raw(raw) }.notify();
        }
    }

    /// Bind to the executor that embeds `raw` while unbound. Raises
    /// `WrongExecutor` if bound to a different executor. `SeqCst`; see
    /// `generation`.
    fn admit(&self, raw: &'static RawExecutor) {
        let raw = raw as *const RawExecutor as *mut RawExecutor;
        let bound = match self.executor.compare_exchange(
            core::ptr::null_mut(),
            raw,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => true,
            Err(bound) => bound == raw,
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
