use crate::interrupt::in_interrupt;
use crate::kernel::hal::CoreId;
use crate::priority::Priority;
use crate::sync::Notify;
use crate::sync::guarded::guard_raw;
use crate::sync::{
    CeilingLock, InterruptLock, LockOps, MutexGuard, NestingLock, PreemptLock, TimedOut, Unlock,
};
use crate::time::Instant;

pub type Condvar<const CORE: CoreId = { CoreId::DEFAULT }> = LockedCondvar<PreemptLock<CORE>>;
pub type CeilingCondvar<const CEILING: Priority, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedCondvar<CeilingLock<CEILING, CORE>>;
pub type InterruptCondvar<const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedCondvar<InterruptLock<CORE>>;

pub struct LockedCondvar<L: NestingLock> {
    notifier: Notify<L>,
}

impl<L: NestingLock> LockedCondvar<L> {
    pub const fn new() -> LockedCondvar<L> {
        LockedCondvar {
            notifier: Notify::new(),
        }
    }

    #[inline(never)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn wait_lock<G: LockOps>(&'static self, guard: &mut G::Guard)
    where
        G::Guard: Unlock,
    {
        // `wait_with` releases the mutex and queues the thread in one
        // section of the notify's lock, which every notifier takes: a
        // notifier that takes the mutex right after the unlock cannot
        // lose the wakeup, and the thread queues at the priority it
        // waits at, without the mutex's ceiling or inherited boost.
        // SAFETY: `guard` is the lock guard of the `MutexGuard` that
        // `wait` holds by value; the data is reached through that
        // `MutexGuard` alone, after this function's `relock` returns.
        self.notifier.wait_with(|| unsafe { guard.unlock() });
        guard.relock();
    }

    /// Release the mutex `guard` holds, wait for a notify, and take the
    /// mutex again. Raises `NotInThread` from an interrupt handler,
    /// `IdleThreadBlocked` from the idle thread, and `BlockedUnderLock`
    /// when, past the release, the thread holds the preempt lock or a
    /// ceiling lock or runs with interrupts disabled.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait<T, G: LockOps>(&'static self, mut guard: MutexGuard<T, G>) -> MutexGuard<T, G>
    where
        G::Guard: Unlock,
    {
        if in_interrupt() {
            // Error: cannot wait condition variable in interrupt handler
            crate::runtime_error!(RuntimeError::NotInThread);
        }

        let raw = guard_raw(&mut guard);

        self.wait_lock::<G>(raw);
        guard
    }

    /// Wait while `condition` holds on the guarded value, testing it
    /// again after each wake. Raises `NotInThread` from an interrupt
    /// handler. Each wait raises `BlockedUnderLock` as
    /// [`wait`](Self::wait) does; with `condition` false at the call, no
    /// wait runs and none is checked.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait_while<T, G: LockOps, F>(
        &'static self,
        mut guard: MutexGuard<T, G>,
        mut condition: F,
    ) -> MutexGuard<T, G>
    where
        F: FnMut(&mut T) -> bool,
        G::Guard: Unlock,
    {
        if in_interrupt() {
            // Error: cannot wait condition variable in interrupt handler
            crate::runtime_error!(RuntimeError::NotInThread);
        }

        while condition(&mut *guard) {
            guard = self.wait(guard);
        }
        guard
    }

    #[inline(never)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn wait_lock_until<G: LockOps>(
        &'static self,
        guard: &mut G::Guard,
        deadline: Instant,
    ) -> Result<(), TimedOut>
    where
        G::Guard: Unlock,
    {
        // The release and the queueing share one section; see `wait_lock`.
        // SAFETY: as in `wait_lock`, for the `MutexGuard` of `wait_until`;
        // this function re-locks on a timeout as well.
        let outcome = self
            .notifier
            .wait_until_with(deadline, || unsafe { guard.unlock() });
        guard.relock();
        outcome
    }

    /// Wait until notified or until `deadline` elapses, whichever
    /// comes first. Returns the re-locked guard on success; drops the
    /// guard (releasing the mutex) and returns `Err(TimedOut)` on
    /// deadline expiry.
    #[inline(always)]
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait_until<T, G: LockOps>(
        &'static self,
        mut guard: MutexGuard<T, G>,
        deadline: Instant,
    ) -> Result<MutexGuard<T, G>, TimedOut>
    where
        G::Guard: Unlock,
    {
        if in_interrupt() {
            crate::runtime_error!(RuntimeError::NotInThread);
        }

        let raw = guard_raw(&mut guard);
        self.wait_lock_until::<G>(raw, deadline)?;
        Ok(guard)
    }

    /// Repeatedly wait until either `condition` becomes false or
    /// `deadline` elapses. On timeout, drops the guard (releasing the
    /// mutex) and returns `Err(TimedOut)`. Checks its caller as
    /// [`wait_while`](Self::wait_while) does.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn wait_while_until<T, G: LockOps, F>(
        &'static self,
        mut guard: MutexGuard<T, G>,
        mut condition: F,
        deadline: Instant,
    ) -> Result<MutexGuard<T, G>, TimedOut>
    where
        F: FnMut(&mut T) -> bool,
        G::Guard: Unlock,
    {
        if in_interrupt() {
            crate::runtime_error!(RuntimeError::NotInThread);
        }

        while condition(&mut *guard) {
            guard = self.wait_until(guard, deadline)?;
        }
        Ok(guard)
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn notify_one(&'static self) {
        self.notifier.notify_one()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn notify_all(&'static self) {
        self.notifier.notify_all()
    }
}

// Task waits.
#[cfg(feature = "async")]
impl<L: NestingLock + 'static> LockedCondvar<L> {
    pub async fn async_wait<T, G: LockOps>(
        &'static self,
        mut guard: MutexGuard<T, G>,
    ) -> MutexGuard<T, G>
    where
        G::Guard: Unlock,
    {
        let raw = guard_raw(&mut guard);

        // Release the mutex only once queued on the notify:
        // `async_wait_with` links the task's entry before it runs the
        // release, so a notifier that takes the mutex right after the
        // unlock cannot lose the wakeup. A task queues at its executor's
        // priority, which the release leaves as it is. A cancellation at
        // the await drops `guard` with the mutex already released, which
        // the `Unlock` contract permits.
        // SAFETY: `raw` is the lock guard of `guard`, which this future
        // owns; the data is reached through `guard` alone, after `relock`
        // returns, and a cancellation drops `guard` without reaching it.
        self.notifier
            .async_wait_with(|| unsafe { raw.unlock() })
            .await;

        raw.relock();

        guard
    }

    pub async fn async_wait_while<T, G: LockOps, F>(
        &'static self,
        mut guard: MutexGuard<T, G>,
        condition: F,
    ) -> MutexGuard<T, G>
    where
        F: FnOnce(&mut T) -> bool + 'static + core::marker::Copy,
        G::Guard: Unlock,
    {
        while condition(&mut *guard) {
            guard = self.async_wait(guard).await;
        }
        guard
    }
}

impl<L: NestingLock> Default for LockedCondvar<L> {
    fn default() -> LockedCondvar<L> {
        LockedCondvar::new()
    }
}
