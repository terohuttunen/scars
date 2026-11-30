//! Thread scheduling: the run queues of one core and the wake, block,
//! yield and switch operations on them.
//!
//! Every function runs inside the core's raw scheduler borrow with the
//! core's preempt-lock key; the queue invariants are those of
//! [`RawScheduler`]. A switch writes the next thread's context pointer
//! for the architecture's exception return; the switch itself happens
//! when the syscall or service call returns. A wake from a wait queue
//! needs the queue's lock: `try_wakeup_thread` and `try_resume_thread`
//! return `Err(())` when a preempted thread holds it, and the caller
//! defers the operation to the deferred-work queue.

use super::{
    ExecStateTag, RESCHEDULE_KIND_BLOCK_CURRENT, RESCHEDULE_KIND_YIELD_TO_EQUAL,
    RESCHEDULE_KIND_YIELD_TO_HIGHER, RawScheduler, Scheduler,
};
use crate::Instant;
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::hal::set_current_thread_context;
use crate::kernel::list::LinkedList;
use crate::kernel::tracing;
use crate::priority::{Priority, PriorityOpt};
use crate::sync::CorePreemptLockKey;
use crate::sync::atomic::Ordering;
use crate::thread::{RawThread, ThreadExecutionState};
use core::pin::Pin;

// Field projections and queue operations.
impl RawScheduler {
    pub(super) fn ready_queue(self: Pin<&Self>) -> Pin<&LinkedList<RawThread, ExecStateTag>> {
        // SAFETY: structural pin projection; the list never moves out of
        // the pinned scheduler.
        unsafe { self.map_unchecked(|s| &s.ready_queue) }
    }

    fn ready_queue_mut(self: Pin<&mut Self>) -> Pin<&mut LinkedList<RawThread, ExecStateTag>> {
        // SAFETY: as in `ready_queue`.
        unsafe { self.map_unchecked_mut(|s| &mut s.ready_queue) }
    }

    pub(super) fn blocked_list(self: Pin<&Self>) -> Pin<&LinkedList<RawThread, ExecStateTag>> {
        // SAFETY: structural pin projection; the list never moves out of
        // the pinned scheduler.
        unsafe { self.map_unchecked(|s| &s.blocked_list) }
    }

    fn blocked_list_mut(self: Pin<&mut Self>) -> Pin<&mut LinkedList<RawThread, ExecStateTag>> {
        // SAFETY: as in `blocked_list`.
        unsafe { self.map_unchecked_mut(|s| &mut s.blocked_list) }
    }

    fn current_thread_mut(self: Pin<&mut Self>) -> &mut Pin<&'static RawThread> {
        // SAFETY: `current_thread` is a `Copy` reference, not a pinned
        // field; writing it moves nothing out of the scheduler.
        unsafe { &mut self.get_unchecked_mut().current_thread }
    }

    /// Link `thread` into the ready queue at its priority. A lock holder
    /// or a preempted thread enters at the head of its priority band;
    /// any other at the tail. Bounded by the ready threads at or above
    /// the priority.
    fn insert_by_priority(
        self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
        preempted: bool,
    ) {
        let thread_priority = thread.priority(pkey);
        if preempted || thread.held_ceiling(pkey).is_some() {
            self.ready_queue_mut().insert_after(thread, |queue_thread| {
                queue_thread.priority(pkey) > thread_priority
            });
        } else {
            self.ready_queue_mut().insert_after(thread, |queue_thread| {
                queue_thread.priority(pkey) >= thread_priority
            });
        }
    }

    /// Set `thread` `Ready` and queue it; `preempted` selects the head
    /// of its priority band. The idle thread is set `Ready` and not
    /// queued. The ready trace marks a thread that was not ready: one
    /// switched out by `switch_thread` stays ready.
    fn insert_to_ready_queue(
        self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
        preempted: bool,
    ) {
        let was_ready = thread.state(pkey) == ThreadExecutionState::Ready;
        thread.set_state(pkey, ThreadExecutionState::Ready);
        if thread.thread_id == self.idle_thread.thread_id {
            return;
        }
        if !was_ready {
            tracing::thread_ready_begin(thread.as_thread_ref());
        }
        self.insert_by_priority(pkey, thread, preempted);
    }

    /// Move a ready `thread` to the band of its current priority, at the
    /// tail.
    #[cfg(feature = "priority-inheritance")]
    pub(super) fn reinsert_to_ready_queue(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) {
        self.as_mut().ready_queue_mut().remove(thread);
        self.insert_by_priority(pkey, thread, false);
    }

    /// Blocked-list order: whether a queued `thread` stays ahead of one
    /// holding `thread_priority`. A holder sorts by descending ceiling;
    /// every holder sorts ahead of the non-holders, which keep arrival
    /// order.
    fn blocked_list_order(
        pkey: CorePreemptLockKey<'_>,
        thread: &RawThread,
        thread_priority: PriorityOpt,
    ) -> bool {
        // SAFETY: threads are `'static` and never move.
        let queue_thread_priority = unsafe { Pin::new_unchecked(thread).held_ceiling(pkey) };

        if queue_thread_priority.is_some() && thread_priority.is_some() {
            queue_thread_priority >= thread_priority
        } else {
            queue_thread_priority.is_some()
        }
    }

    /// Set `thread` `Blocked` and link it into the blocked list at its
    /// held ceiling. Raises `IdleThreadBlocked` for the idle thread.
    /// Bounded by the blocked threads ahead of it.
    fn insert_to_blocked_queue(
        self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) {
        thread.set_state(pkey, ThreadExecutionState::Blocked);
        if thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadBlocked);
        }

        let thread_priority = thread.held_ceiling(pkey);
        self.blocked_list_mut()
            .insert_after(thread, |queue_thread| {
                Self::blocked_list_order(pkey, queue_thread, thread_priority)
            });
    }

    /// Move a blocked `thread` to its current held-ceiling rank, and to
    /// its current waiting priority in the wait queue it is queued on.
    /// A wait queue held by a preempted thread defers the reorder to
    /// `OP_REINSERT_WAIT_QUEUE`, which applies the priority current at
    /// its drain.
    #[cfg(feature = "priority-inheritance")]
    pub(super) fn reinsert_to_blocked_queue(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) {
        self.as_mut().blocked_list_mut().remove(thread);
        let thread_priority = thread.held_ceiling(pkey);
        self.blocked_list_mut()
            .insert_after(thread, |queue_thread| {
                Self::blocked_list_order(pkey, queue_thread, thread_priority)
            });

        if let Some(handle) = thread.wait_queue(pkey) {
            let entry = thread.get_wait_entry();
            // SAFETY: `handle` was written by the arm of the wait the
            // thread is blocked in, so it refers to a live wait queue.
            if unsafe { handle.try_reinsert(thread.waiting_priority(pkey), entry) }.is_err() {
                thread.schedule_deferred_op(RawThread::OP_REINSERT_WAIT_QUEUE);
            }
        }
    }
}

// Thread scheduling.
impl RawScheduler {
    /// Wake `thread` at the end of its deadline: unlink it from the wait
    /// list it is queued on, mark the wait timed out when this wake
    /// unlinked the entry or the wait is an event wait, and make the
    /// thread ready when it is blocked. `Err(())` when a preempted
    /// thread holds the wait queue; nothing has changed, and the caller
    /// defers the wake.
    /// Raises `IdleThreadBlocked` for the idle thread. Pends a yield
    /// when the woken thread outranks the current thread and every
    /// held ceiling.
    pub(crate) fn try_wakeup_thread(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) -> Result<(), ()> {
        if thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadBlocked);
        }

        // The timed-out flag is set only when this wake unlinked the
        // entry. An entry a notifier popped ends the wait as notified:
        // the notifier may have transferred a resource to the thread.
        if let Some(handle) = thread.wait_queue(pkey) {
            let wait_entry = thread.get_wait_entry();
            // SAFETY: `handle` was written by the arm of the wait the
            // thread is blocked in, so it refers to a live wait queue.
            let removed = unsafe { handle.try_remove(pkey, wait_entry)? };
            thread.disarm_wait(pkey);
            if removed {
                thread.set_wait_timed_out(pkey, true);
            }
        }

        // An event wait publishes its `WaitEvents` for the duration of
        // the wait; the outcome is written there.
        let wait_events_ptr = thread
            .current_wait_events
            .load(crate::sync::atomic::Ordering::SeqCst);
        if !wait_events_ptr.is_null() {
            // SAFETY: the pointer is published by the waiting thread in
            // its syscall and cleared by it after the wait returns; the
            // `WaitEvents` lives in that thread's frame for the whole
            // interval, and the thread is blocked while the timer fires.
            let wait_events = unsafe { &*wait_events_ptr };
            wait_events.set_outcome(crate::events::WaitOutcome::TimedOut);
        }

        match thread.state(pkey) {
            ThreadExecutionState::Blocked => {
                self.as_mut().blocked_list_mut().remove(thread);
                self.as_mut().insert_to_ready_queue(pkey, thread, false);

                // From the timer drain inside `reschedule` the pend costs
                // one further service call; from the deferred-work drain
                // it is what schedules the woken thread.
                let current_priority = self.current_thread.priority(pkey);
                let locks_priority = self.as_ref().locks_priority_ceiling(pkey);
                let min_priority = current_priority.max_valid(locks_priority);
                if min_priority < thread.priority(pkey) {
                    Scheduler::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER)
                }
            }
            _ => (),
        }

        Ok(())
    }

    /// Make `thread` ready: unlink it from the wait queue it is queued
    /// on, cancel its deadline, and queue it when it is blocked or
    /// started. A ready or running thread is left as it is; a created
    /// thread has no context to run. `Err(())` when a preempted thread
    /// holds the wait queue; nothing has changed, and the caller defers
    /// the resume. Pends a yield when the thread outranks the current
    /// thread and every held ceiling.
    pub(crate) fn try_resume_thread(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) -> Result<(), ()> {
        if let Some(handle) = thread.wait_queue(pkey) {
            let wait_entry = thread.get_wait_entry();
            // SAFETY: as in `try_wakeup_thread`.
            let _removed = unsafe { handle.try_remove(pkey, wait_entry)? };
            thread.disarm_wait(pkey);
        }

        match thread.state(pkey) {
            ThreadExecutionState::Ready | ThreadExecutionState::Running => {}
            ThreadExecutionState::Blocked => {
                thread.set_wakeup_deadline(pkey, self.as_mut(), None);
                // A wake the timer deferred to the work queue is
                // cancelled: it would end the thread's next wait.
                thread
                    .get_pending_work()
                    .pending_mask
                    .fetch_and(!RawThread::OP_WAKEUP, Ordering::Relaxed);
                self.as_mut().blocked_list_mut().remove(thread);
                self.as_mut().insert_to_ready_queue(pkey, thread, false);
            }
            ThreadExecutionState::Created => {}
            ThreadExecutionState::Started => {
                self.as_mut().insert_to_ready_queue(pkey, thread, false);
            }
        }

        let current_priority = self.current_thread.priority(pkey);
        let locks_priority = self.as_ref().locks_priority_ceiling(pkey);
        let min_priority = current_priority.max_valid(locks_priority);
        if min_priority < thread.priority(pkey) {
            Scheduler::set_pending_reschedule(RESCHEDULE_KIND_YIELD_TO_HIGHER)
        }
        Ok(())
    }

    /// Block the current thread: switch to the next eligible thread, arm
    /// the switched-out thread's deadline, when there is one, and link it
    /// into the blocked list. The block is traced ahead of the switch.
    fn suspend_current(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        deadline: Option<Instant>,
    ) {
        tracing::thread_ready_end(self.current_thread.as_thread_ref());
        let next = self.as_mut().pop_next_eligible(pkey);
        let thread = self.as_mut().switch_thread(pkey, next);
        thread.set_wakeup_deadline(pkey, self.as_mut(), deadline);
        self.insert_to_blocked_queue(pkey, thread);
    }

    /// Raise `KernelPanic::StackOverflow` when the current thread's
    /// stack canary is gone.
    fn check_stack_overflow(&self) {
        // SAFETY: `current_thread` has been attached, and `attach` writes
        // the stack.
        if !unsafe { self.current_thread.stack.assume_init_ref() }.is_alive() {
            let error = KernelPanic::StackOverflow {
                thread_name: self.current_thread.name,
                // SAFETY: as for `is_alive`.
                stack_size: unsafe { self.current_thread.stack.assume_init_ref().size() },
            };
            kernel_panic(&error);
        }
    }

    /// Make `new` the current thread and return the thread switched out,
    /// set `Ready`; the caller queues it. Writes `new`'s context pointer
    /// for the exception return that performs the switch. Raises
    /// `KernelPanic::StackOverflow` for the thread switched out.
    fn switch_thread(
        self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        new: Pin<&'static RawThread>,
    ) -> Pin<&'static RawThread> {
        self.check_stack_overflow();

        // The exception return saves the live threshold into the
        // switched-out thread's context; the value saved is the one its
        // held ceilings dictate.
        Scheduler::set_ceiling(self.current_thread.held_ceiling(pkey));

        new.set_state(pkey, ThreadExecutionState::Running);

        let idle_thread_id = self.idle_thread.thread_id;
        // SAFETY: `new` is a `'static` thread, whose context stays in
        // place while it is current; `pkey` holds this core's preempt
        // lock.
        unsafe { set_current_thread_context(new.context.as_ptr()) };
        let old = core::mem::replace(self.current_thread_mut(), new);

        // The idle thread is traced as the core's idle state, never as a
        // thread executing.
        if old.thread_id != idle_thread_id {
            tracing::thread_exec_end(old.as_thread_ref());
        }
        if new.thread_id == idle_thread_id {
            tracing::system_idle();
        } else {
            tracing::thread_exec_begin(new.as_thread_ref());
        }
        old.set_state(pkey, ThreadExecutionState::Ready);

        old
    }

    /// Pop the ready thread to run in place of a blocking current
    /// thread: the ready queue's head when it outranks every held
    /// ceiling, the idle thread when it does not. A thread at or below
    /// a held ceiling could take the held lock, which the
    /// immediate-ceiling protocol excludes.
    fn pop_next_eligible(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
    ) -> Pin<&'static RawThread> {
        let locks_ceiling = self
            .as_ref()
            .locks_priority_ceiling(pkey)
            .unwrap_or_default(Priority::MIN);

        self.as_mut()
            .ready_queue_mut()
            .pop_front_if(|ready| ready.priority(pkey) > locks_ceiling)
            .unwrap_or(self.idle_thread)
    }

    /// The highest ceiling held by the current thread or any blocked
    /// thread: the blocked list's head holds the highest of the blocked.
    fn locks_priority_ceiling(self: Pin<&Self>, pkey: CorePreemptLockKey<'_>) -> PriorityOpt {
        if let Some(blocked_thread) = self.blocked_list().head() {
            let blocked_prio = blocked_thread.held_ceiling(pkey);
            let current_prio = self.current_thread.held_ceiling(pkey);
            blocked_prio.max(current_prio)
        } else {
            self.current_thread.held_ceiling(pkey)
        }
    }

    /// Apply `kind`: block the current thread, or switch to the ready
    /// queue's head when it qualifies. A block that commits ends the
    /// reschedule; one a wake already cancelled falls through to the
    /// yield bits.
    pub(super) fn reschedule_threads<'key>(
        mut self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'key>,
        kind: usize,
    ) {
        if (kind & RESCHEDULE_KIND_BLOCK_CURRENT) != 0 {
            if self.as_mut().block_current(pkey) {
                return;
            }
            if (kind & (RESCHEDULE_KIND_YIELD_TO_EQUAL | RESCHEDULE_KIND_YIELD_TO_HIGHER)) == 0 {
                return;
            }
        }

        let current_priority = self.current_thread.priority(pkey);
        // The switch-in candidate must outrank every held ceiling: a
        // yield from a holder must not hand the core to a peer that would
        // take the held lock.
        let locks_ceiling = self
            .as_ref()
            .locks_priority_ceiling(pkey)
            .unwrap_or_default(Priority::MIN);

        let next = if (kind & RESCHEDULE_KIND_YIELD_TO_EQUAL) != 0 {
            self.as_mut()
                .ready_queue_mut()
                .pop_front_if(|ready| {
                    let p = ready.priority(pkey);
                    p >= current_priority && p > locks_ceiling
                })
                .unwrap_or(self.current_thread)
        } else if (kind & RESCHEDULE_KIND_YIELD_TO_HIGHER) != 0 {
            self.as_mut()
                .ready_queue_mut()
                .pop_front_if(|ready| {
                    let p = ready.priority(pkey);
                    p > current_priority && p > locks_ceiling
                })
                .unwrap_or(self.current_thread)
        } else {
            kernel_panic(&KernelPanic::InvalidRescheduleKind { kind });
        };

        if next.thread_id != self.current_thread.thread_id {
            let previous = self.as_mut().switch_thread(pkey, next);
            // A thread that yielded takes its turn behind its equals; a
            // preempted one resumes ahead of them.
            let preempted = (kind & RESCHEDULE_KIND_YIELD_TO_EQUAL) == 0;
            self.insert_to_ready_queue(pkey, previous, preempted);
        }
    }

    /// Block the current thread until `wakeup_time` and switch to the
    /// next eligible thread. Raises `IdleThreadBlocked` for the idle
    /// thread and `BlockedUnderLock` for a thread holding a ceiling
    /// lock.
    pub(super) fn delay_thread_until(
        self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        wakeup_time: Instant,
    ) {
        if self.current_thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadBlocked);
        }
        if self.current_thread.held_ceiling(pkey).is_some() {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }

        self.suspend_current(pkey, Some(wakeup_time));
    }

    /// Commit the block the current thread requested with
    /// `RESCHEDULE_KIND_BLOCK_CURRENT`: the requester armed a wait queue
    /// and, for a deadlined block, wrote `pending_block_deadline` before
    /// pending. `true` when the thread is suspended; `false` when a wake
    /// disarmed the wait between the request and the drain, in which
    /// case the deadline is dropped and the timed-out flag stays as the
    /// wake left it.
    /// Raises `IdleThreadBlocked` for the idle thread and
    /// `BlockedUnderLock` for a thread holding a ceiling lock, which the
    /// calls that may block raise on entry ahead of the request.
    fn block_current(self: Pin<&mut Self>, pkey: CorePreemptLockKey<'_>) -> bool {
        if self.current_thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadBlocked);
        }
        if self.current_thread.held_ceiling(pkey).is_some() {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }

        if self.current_thread.wait_queue(pkey).is_none() {
            let _ = self.current_thread.take_pending_block_deadline(pkey);
            return false;
        }

        // The flag reports this suspend alone.
        self.current_thread.set_wait_timed_out(pkey, false);

        let deadline = self.current_thread.take_pending_block_deadline(pkey);

        self.suspend_current(pkey, deadline);
        true
    }

    /// The event-wait syscall: complete the wait from the pending events
    /// when they satisfy it, report `WouldBlock` when they do not and
    /// the call may not suspend, and block the current thread until
    /// `deadline` otherwise. A wait that may suspend raises
    /// `IdleThreadBlocked` for the idle thread and `BlockedUnderLock`
    /// for a thread holding a ceiling lock; whether it may follows
    /// from `nonblocking` and the wait's options alone, never from the
    /// events pending at the call.
    ///
    /// The wait is published in `current_wait_events` before the pending
    /// events are read, and a sender ORs its events before it reads the
    /// publication, both `SeqCst`: one side observes the other, so a
    /// send that lands during the call either satisfies the read here
    /// or resumes the thread. A resume posted while the syscall holds
    /// the preempt lock is drained at the lock's release, after the
    /// block. A suspended wait leaves its events pending: a partly
    /// matched `wait_all` keeps what it collected, and the waiter takes
    /// them after the syscall returns.
    pub(crate) fn wait_current_thread_event(
        self: Pin<&mut Self>,
        pkey: CorePreemptLockKey<'_>,
        wait_events: *mut crate::WaitEvents,
        deadline: Option<Instant>,
        nonblocking: bool,
    ) {
        // SAFETY: `wait_events` is the syscall argument, a `WaitEvents`
        // in the calling thread's frame, live until the syscall returns.
        let wait_events = unsafe { &*wait_events };

        let may_suspend = !nonblocking && !wait_events.no_wait();

        if may_suspend && self.current_thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadBlocked);
        }
        if may_suspend && self.current_thread.held_ceiling(pkey).is_some() {
            crate::runtime_error!(RuntimeError::BlockedUnderLock);
        }

        let waiting_thread = self.current_thread;

        waiting_thread
            .current_wait_events
            .store(wait_events as *const _ as *mut _, Ordering::SeqCst);

        let all_pending = waiting_thread.pending_events.load(Ordering::SeqCst);

        if wait_events.should_resume(all_pending) {
            wait_events.consume_pending_events(waiting_thread);
            waiting_thread
                .current_wait_events
                .store(core::ptr::null_mut(), Ordering::SeqCst);
            return;
        }

        if !may_suspend {
            wait_events.set_outcome(crate::events::WaitOutcome::WouldBlock);
            waiting_thread
                .current_wait_events
                .store(core::ptr::null_mut(), Ordering::SeqCst);
            return;
        }

        self.suspend_current(pkey, deadline);
    }
}
