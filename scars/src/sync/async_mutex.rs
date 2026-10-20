//! Async mutex for tasks running on a single executor.
//!
//! The mutex binds to the executor whose task first acquires it, for the
//! rest of the program; an acquisition from any other executor raises
//! `RuntimeError::WrongExecutor`. A contended `lock()` self-requeues the
//! task; releasing the guard wakes the executor so a waiter re-polls.
//!
//! An `AsyncMutex` is a plain `static`. For cross-executor / thread / interrupt
//! messaging use the synchronous [`Channel`](crate::sync::channel).

use crate::runtime_error;
use crate::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use crate::task::executor::RawExecutor;
use crate::task::{ExecutorHandle, LocalExecutor, task_and_executor};
use core::cell::UnsafeCell;
use core::future::poll_fn;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::task::Poll;

pub struct AsyncMutex<T> {
    /// Null while unbound, else the bound executor's queues, which
    /// identify it. Written once, by the compare-exchange of the first
    /// acquisition.
    executor: AtomicPtr<RawExecutor>,
    /// `true` while a guard lives. Set by the acquiring `swap` in the
    /// bound executor's context; cleared by the guard's drop in any
    /// context. The drop's `Release` store pairs with the `Acquire` swap
    /// of the next acquisition.
    held: AtomicBool,
    /// The guarded value. Referenced through the guard alone while `held`
    /// is set; `new` writes it.
    value: UnsafeCell<T>,
}

// SAFETY: `held` admits one guard at a time, so at most one reference to
// `value` is live. A guard may drop in another context, as a task output
// read through `join`, hence `T: Send`.
unsafe impl<T: Send> Sync for AsyncMutex<T> {}

impl<T> AsyncMutex<T> {
    pub const fn new(value: T) -> AsyncMutex<T> {
        AsyncMutex {
            executor: AtomicPtr::new(core::ptr::null_mut()),
            held: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Acquire the mutex, parking the task until it is free. Binds to the
    /// task's executor while unbound.
    ///
    /// Raises [`WrongExecutor`](crate::kernel::RuntimeError::WrongExecutor)
    /// if the mutex is bound to a different executor, and
    /// [`ForeignWaker`](crate::kernel::RuntimeError::ForeignWaker) for a
    /// poll with a waker other than a running task's, or outside a poll
    /// cycle of that task's executor.
    pub async fn lock(&self) -> AsyncMutexGuard<'_, T> {
        poll_fn(|cx| {
            let (task, executor) = task_and_executor(cx);
            match self.try_acquire(executor) {
                Some(guard) => Poll::Ready(guard),
                None => {
                    executor.resume_task(task);
                    Poll::Pending
                }
            }
        })
        .await
    }

    /// Acquire the mutex without waiting; `None` while a guard lives.
    /// Binds to the calling context's executor while unbound.
    ///
    /// Raises [`WrongExecutor`](crate::kernel::RuntimeError::WrongExecutor)
    /// if the mutex is bound to a different executor. Panics when the
    /// calling context has no executor.
    pub fn try_lock(&self) -> Option<AsyncMutexGuard<'_, T>> {
        self.try_acquire(LocalExecutor::borrow().handle())
    }

    /// One acquisition attempt for `executor`, which binds the mutex while
    /// it is unbound. Raises `WrongExecutor` if the mutex is bound to a
    /// different executor.
    fn try_acquire(&self, executor: ExecutorHandle) -> Option<AsyncMutexGuard<'_, T>> {
        self.admit(executor.raw());
        if self.held.swap(true, Ordering::Acquire) {
            return None;
        }
        Some(AsyncMutexGuard {
            mutex: self,
            executor,
            _value: PhantomData,
        })
    }

    /// Bind to the executor that embeds `raw` while unbound. Raises
    /// `WrongExecutor` if bound to a different executor. `Relaxed`: the
    /// word identifies an executor and orders no other access; `held`
    /// orders the value.
    fn admit(&self, raw: &'static RawExecutor) {
        let raw = raw as *const RawExecutor as *mut RawExecutor;
        let bound = match self.executor.compare_exchange(
            core::ptr::null_mut(),
            raw,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => true,
            Err(bound) => bound == raw,
        };
        if !bound {
            runtime_error!(RuntimeError::WrongExecutor);
        }
    }
}

/// Exclusive access to an [`AsyncMutex`]'s value; releases the mutex when
/// dropped. A task may hold it across an `.await`.
pub struct AsyncMutexGuard<'a, T> {
    /// The mutex this guard locks; [`AsyncCondvar`](crate::sync::AsyncCondvar)
    /// re-acquires it after waiting.
    pub(crate) mutex: &'a AsyncMutex<T>,
    /// The bound executor; the release notifies it so a waiting task
    /// re-polls.
    pub(crate) executor: ExecutorHandle,
    /// The guard is `Sync` only for `T: Sync`: `deref` hands out `&T`.
    _value: PhantomData<&'a mut T>,
}

impl<T> Deref for AsyncMutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: `held` is set for this guard alone.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T> DerefMut for AsyncMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: `held` is set for this guard alone.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T> Drop for AsyncMutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.held.store(false, Ordering::Release);
        self.executor.notify();
    }
}
