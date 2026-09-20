//! Thread scheduling: the ready and blocked run queues and the
//! block/yield/switch logic. Compiled only with `multithreading`.

use super::{
    ExecStateTag, RESCHEDULE_KIND_BLOCK_CURRENT, RESCHEDULE_KIND_YIELD_TO_EQUAL,
    RESCHEDULE_KIND_YIELD_TO_HIGHER, RawScheduler, Scheduler,
};
use crate::Instant;
use crate::kernel::exception::{KernelError, handle_kernel_error};
use crate::kernel::hal::set_current_thread_context;
use crate::kernel::list::LinkedList;
use crate::kernel::tracing;
use crate::priority::{Priority, PriorityOpt};
use crate::sync::PreemptLockKey;
use crate::sync::atomic::Ordering;
use crate::thread::{IDLE_THREAD_ID, RawThread, ThreadExecutionState};
use core::pin::Pin;

// Field projections and queue operations.
impl RawScheduler {
    pub(super) fn ready_queue(self: Pin<&Self>) -> Pin<&LinkedList<RawThread, ExecStateTag>> {
        unsafe { self.map_unchecked(|s| &s.ready_queue) }
    }

    fn ready_queue_mut(self: Pin<&mut Self>) -> Pin<&mut LinkedList<RawThread, ExecStateTag>> {
        unsafe { self.map_unchecked_mut(|s| &mut s.ready_queue) }
    }

    pub(super) fn blocked_list(self: Pin<&Self>) -> Pin<&LinkedList<RawThread, ExecStateTag>> {
        unsafe { self.map_unchecked(|s| &s.blocked_list) }
    }

    fn blocked_list_mut(self: Pin<&mut Self>) -> Pin<&mut LinkedList<RawThread, ExecStateTag>> {
        unsafe { self.map_unchecked_mut(|s| &mut s.blocked_list) }
    }

    fn current_thread_mut(self: Pin<&mut Self>) -> &mut Pin<&'static RawThread> {
        unsafe { &mut self.get_unchecked_mut().current_thread }
    }

    // Queue operations.
    /// Insert `thread` into the ready queue at its priority. A thread
    /// holding a lock goes to the head of its priority band so it can
    /// finish its critical section; a preempted thread goes to the
    /// head so it resumes ahead of its equals; any other goes to the
    /// tail, so equal priorities take turns.
    fn insert_by_priority(
        self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
        preempted: bool,
    ) {
        let thread_priority = thread.priority(pkey);
        if preempted || thread.held_ceiling(pkey).is_some() {
            self.ready_queue_mut().insert_after(thread, |queue_thread| {
                queue_thread.priority.get(pkey) > thread_priority
            });
        } else {
            self.ready_queue_mut().insert_after(thread, |queue_thread| {
                queue_thread.priority.get(pkey) >= thread_priority
            });
        }
    }

    /// Make `thread` ready; `preempted` selects the head of its
    /// priority band.
    fn insert_to_ready_queue(
        self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
        preempted: bool,
    ) {
        thread.state.set(pkey, ThreadExecutionState::Ready);
        if thread.thread_id == self.idle_thread.thread_id {
            // Idle thread is always ready, but it is never inserted to ready queue.
            return;
        }
        tracing::thread_ready_begin(thread.as_thread_ref());
        self.insert_by_priority(pkey, thread, preempted);
    }

    // Reinsert when priority changes
    #[cfg(feature = "priority-inheritance")]
    pub(super) fn reinsert_to_ready_queue(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) {
        // Reinsert to ready queue
        self.as_mut().ready_queue_mut().remove(thread);
        self.insert_by_priority(pkey, thread, false);
    }

    fn blocked_list_order(
        pkey: PreemptLockKey<'_>,
        thread: &RawThread,
        thread_priority: PriorityOpt,
    ) -> bool {
        let queue_thread_priority = unsafe { Pin::new_unchecked(thread).held_ceiling(pkey) };

        if queue_thread_priority.is_some() && thread_priority.is_some() {
            queue_thread_priority >= thread_priority
        } else {
            // A queued thread holding a lock sorts ahead of one holding
            // none; two lock-free threads keep their arrival order.
            queue_thread_priority.is_some()
        }
    }

    fn insert_to_blocked_queue(
        self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) {
        thread.state.set(pkey, ThreadExecutionState::Blocked);
        if thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadSuspend);
        }

        tracing::thread_ready_end(thread.as_thread_ref());
        let thread_priority = thread.held_ceiling(pkey);
        self.blocked_list_mut()
            .insert_after(thread, |queue_thread| {
                Self::blocked_list_order(pkey, queue_thread, thread_priority)
            });
    }

    #[cfg(feature = "priority-inheritance")]
    pub(super) fn reinsert_to_blocked_queue(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) {
        // Reinsert to blocked list
        self.as_mut().blocked_list_mut().remove(thread);
        let thread_priority = thread.held_ceiling(pkey);
        self.blocked_list_mut()
            .insert_after(thread, |queue_thread| {
                Self::blocked_list_order(pkey, queue_thread, thread_priority)
            });

        // If thread is waiting in a queue, reinsert at its new priority.
        // If the queue's lock isn't acquirable from this context, defer
        // the reorder — the deferred-op path retries with the
        // then-current priority.
        if let Some(handle) = thread.wait_queue.get(pkey) {
            let entry = thread.get_wait_entry();
            if unsafe { handle.try_reinsert(thread.waiting_priority(pkey), entry) }.is_err() {
                thread.schedule_deferred_op(RawThread::OP_REINSERT_WAIT_QUEUE);
            }
        }
    }
}

// Thread scheduling.
impl RawScheduler {
    /// Try to wakeup a thread. If removing the thread
    /// from the wait queue is not safe right now, returns Err(()).
    pub(crate) fn try_wakeup_thread(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) -> Result<(), ()> {
        if thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadSuspend);
        }

        // Remove thread from a wait queue if it is waiting in one. If
        // the queue's lock isn't acquirable from this context, return
        // Err(()) so the caller can defer.
        //
        // The per-thread timed-out flag is set only when this wake
        // actually unlinked the entry: then the timer terminated the
        // wait. If a notifier already popped the entry, the notify
        // won and the wait must not report `TimedOut` (the notifier
        // may have transferred a resource to this thread).
        if let Some(handle) = thread.wait_queue.get(pkey) {
            let wait_entry = thread.get_wait_entry();
            let removed = unsafe { handle.try_remove(pkey, wait_entry)? };
            thread.disarm_wait(pkey);
            if removed {
                thread.set_wait_timed_out(pkey, true);
            }
        }

        // Set timeout flag if thread has current wait events (indicating it timed out)
        let wait_events_ptr = thread
            .current_wait_events
            .load(crate::sync::atomic::Ordering::SeqCst);
        if !wait_events_ptr.is_null() {
            let wait_events = unsafe { &*wait_events_ptr };
            wait_events.set_outcome(crate::events::WaitOutcome::TimedOut);
        }

        match thread.state.get(pkey) {
            ThreadExecutionState::Blocked => {
                self.as_mut().blocked_list_mut().remove(thread);
                self.as_mut().insert_to_ready_queue(pkey, thread, false);

                // Pend a preemption check. From the timer drain inside
                // `reschedule` this costs one extra service call; from
                // the deferred-work dispatch it is the only thing that
                // schedules the woken thread at all.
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

    /// Try to resume a thread. If removing the thread
    /// from the wait queue is not safe right now, returns Err(()).
    pub(crate) fn try_resume_thread(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
    ) -> Result<(), ()> {
        // Remove thread from a wait queue if it is waiting in one. If
        // the queue's lock isn't acquirable from this context, return
        // Err(()) so the caller can defer.
        if let Some(handle) = thread.wait_queue.get(pkey) {
            let wait_entry = thread.get_wait_entry();
            let _removed = unsafe { handle.try_remove(pkey, wait_entry)? };
            thread.disarm_wait(pkey);
        }

        match thread.state.get(pkey) {
            ThreadExecutionState::Ready | ThreadExecutionState::Running => {
                // Thread is already in ready queue or running
            }
            ThreadExecutionState::Blocked => {
                // Clear any wakeup deadline; this also removes the timer from
                // the timer queue and reprograms the alarm.
                thread.set_wakeup_deadline(pkey, self.as_mut(), None);
                // Cancel any deferred OP_WAKEUP: if the timer already fired
                // and deferred its wakeup to the work queue, this notify wins
                // and the pending mask entry must not fire against this thread's
                // next wait.
                thread
                    .get_pending_work()
                    .pending_mask
                    .fetch_and(!RawThread::OP_WAKEUP, Ordering::Relaxed);
                self.as_mut().blocked_list_mut().remove(thread);
                self.as_mut().insert_to_ready_queue(pkey, thread, false);
            }
            ThreadExecutionState::Created => {
                // Created thread does not yet have a closure, so it cannot be resumed
                // until it becomes Started.
            }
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

    fn block_thread(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        thread: Pin<&'static RawThread>,
        deadline: Option<Instant>,
    ) {
        thread.set_wakeup_deadline(pkey, self.as_mut(), deadline);
        self.insert_to_blocked_queue(pkey, thread);
    }

    fn check_stack_overflow(&self) {
        if !unsafe { self.current_thread.stack.assume_init_ref() }.is_alive() {
            let error = KernelError::StackOverflow {
                thread_name: self.current_thread.name,
                stack_size: unsafe { self.current_thread.stack.assume_init_ref().size() },
            };
            handle_kernel_error(&error);
        }
    }

    fn switch_thread(
        self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        new: Pin<&'static RawThread>,
    ) -> Pin<&'static RawThread> {
        // Whenever current thread is switched out, check its stack canary for
        // stack overflow that could have occurred during the thread execution.
        self.check_stack_overflow();

        // Whatever threshold is live gets captured into `current_thread`'s
        // saved context below. Force it to match its own held ceiling
        // locks first, in case something else left a different value live.
        Scheduler::set_ceiling(self.current_thread.held_ceiling(pkey));

        new.state.set(pkey, ThreadExecutionState::Running);

        let new_thread_ref = new.as_thread_ref();
        if new.thread_id == IDLE_THREAD_ID {
            tracing::system_idle();
        }

        set_current_thread_context(new.context.as_ptr());
        let old = core::mem::replace(self.current_thread_mut(), new);

        tracing::thread_exec_end(old.as_thread_ref());
        tracing::thread_exec_begin(new_thread_ref);
        old.state.set(pkey, ThreadExecutionState::Ready);

        old
    }

    /// Highest-priority ready thread that outranks every ceiling held by
    /// the current or blocked threads, or the idle thread if none does.
    /// A thread at or below a held ceiling must not run: it could take
    /// the same lock and violate the immediate-ceiling protocol.
    fn pop_next_eligible(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
    ) -> Pin<&'static RawThread> {
        let locks_ceiling = self
            .as_ref()
            .locks_priority_ceiling(pkey)
            .unwrap_or_default(Priority::MIN);

        self.as_mut()
            .ready_queue_mut()
            .pop_front_if(|ready| ready.priority.get(pkey) > locks_ceiling)
            .unwrap_or(self.idle_thread)
    }

    fn locks_priority_ceiling(self: Pin<&Self>, pkey: PreemptLockKey<'_>) -> PriorityOpt {
        if let Some(blocked_thread) = self.blocked_list().head() {
            let blocked_prio = blocked_thread.held_ceiling(pkey);
            let current_prio = self.current_thread.held_ceiling(pkey);
            blocked_prio.max(current_prio)
        } else {
            self.current_thread.held_ceiling(pkey)
        }
    }

    /// Applies the thread-scheduling outcome of a reschedule once the
    /// timer queue has been drained: blocks the current thread, or
    /// switches to the highest-priority eligible ready thread, per `kind`.
    pub(super) fn reschedule_threads<'key>(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'key>,
        kind: usize,
    ) {
        // Drain-driven block: the commit site has armed the wait and
        // written `pending_block_deadline`. When the block commits,
        // any yield bits ORed in are moot (we switched away). On the
        // gate path (a notifier already disarmed the wait) fall
        // through so co-pended yield bits are still honored.
        if (kind & RESCHEDULE_KIND_BLOCK_CURRENT) != 0 {
            if self.as_mut().block_current(pkey) {
                return;
            }
            if (kind & (RESCHEDULE_KIND_YIELD_TO_EQUAL | RESCHEDULE_KIND_YIELD_TO_HIGHER)) == 0 {
                return;
            }
        }

        let current_priority = self.current_thread.priority(pkey);
        // Threads at or below any held mutex's ceiling cannot run while
        // the holder is still in its critical section — otherwise they
        // could try to take the same mutex and the immediate-ceiling
        // protocol would be violated (panic at ceiling_lock.rs:140).
        // The blocking primitives below (`delay_thread_until`,
        // `wait_current_thread`, `wait_current_thread_event`) apply the
        // same filter; yield must do so too or a `thread_yield()` from
        // a boosted holder can hand the CPU to a same-priority peer
        // that immediately panics inside `lock()`.
        let locks_ceiling = self
            .as_ref()
            .locks_priority_ceiling(pkey)
            .unwrap_or_default(Priority::MIN);

        let next = if (kind & RESCHEDULE_KIND_YIELD_TO_EQUAL) != 0 {
            // Any thread at or above current priority, but strictly
            // above any held lock's ceiling.
            self.as_mut()
                .ready_queue_mut()
                .pop_front_if(|ready| {
                    let p = ready.priority.get(pkey);
                    p >= current_priority && p > locks_ceiling
                })
                .unwrap_or(self.current_thread)
        } else if (kind & RESCHEDULE_KIND_YIELD_TO_HIGHER) != 0 {
            // Any thread strictly above current priority, and above
            // any held lock's ceiling.
            self.as_mut()
                .ready_queue_mut()
                .pop_front_if(|ready| {
                    let p = ready.priority.get(pkey);
                    p > current_priority && p > locks_ceiling
                })
                .unwrap_or(self.current_thread)
        } else {
            unreachable!();
        };

        if next.thread_id != self.current_thread.thread_id {
            let previous = self.as_mut().switch_thread(pkey, next);
            // A thread that yielded takes its turn behind its equals; a
            // preempted one resumes ahead of them.
            let preempted = (kind & RESCHEDULE_KIND_YIELD_TO_EQUAL) == 0;
            self.insert_to_ready_queue(pkey, previous, preempted);
        }
    }

    pub(super) fn delay_thread_until(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        wakeup_time: Instant,
    ) {
        if self.current_thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadSuspend);
        }

        let next = self.as_mut().pop_next_eligible(pkey);

        let previous = self.as_mut().switch_thread(pkey, next);
        self.as_mut()
            .block_thread(pkey, previous, Some(wakeup_time));
    }

    /// Drain-driven block: invoked from `reschedule` when the
    /// `RESCHEDULE_KIND_BLOCK_CURRENT` bit is set. The commit site
    /// (`Protected::with_barrier{,_until}`) is responsible for
    /// enqueuing the thread on a wait list (arming `wait_queue`) and
    /// for writing `pending_block_deadline` before pending the kind.
    /// Returns `true` if the current thread was suspended, `false` on
    /// the gate path (the wait was already disarmed by a wake).
    fn block_current(mut self: Pin<&mut Self>, pkey: PreemptLockKey<'_>) -> bool {
        if self.current_thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadSuspend);
        }

        // Gate: notify or timer may have removed us between commit and
        // drain. Drop the deadline the commit site wrote (an untimed
        // block must not pick it up later) and let `wait_timed_out`
        // stay as the wake path left it.
        if self.current_thread.wait_queue.get(pkey).is_none() {
            let _ = self.current_thread.take_pending_block_deadline(pkey);
            return false;
        }

        // From here we definitely suspend. Reset the per-thread
        // timed-out flag so the post-wake read reflects only this
        // suspend.
        self.current_thread.set_wait_timed_out(pkey, false);

        let deadline = self.current_thread.take_pending_block_deadline(pkey);

        let next = self.as_mut().pop_next_eligible(pkey);

        let blocked_thread = self.as_mut().switch_thread(pkey, next);

        self.block_thread(pkey, blocked_thread, deadline);
        true
    }

    pub(crate) fn wait_current_thread_event(
        mut self: Pin<&mut Self>,
        pkey: PreemptLockKey<'_>,
        wait_events: *mut crate::WaitEvents,
        deadline: Option<Instant>,
        nonblocking: bool,
    ) {
        let wait_events = unsafe { &*wait_events };

        // Whether this call is permitted to suspend. It follows from the
        // entry point and the context's options alone, never from the
        // events that happen to be pending, so the idle rule below does
        // not depend on timing.
        let may_suspend = !nonblocking && !wait_events.no_wait();

        if may_suspend && self.current_thread.thread_id == self.idle_thread.thread_id {
            crate::runtime_error!(RuntimeError::IdleThreadSuspend);
        }

        let waiting_thread = self.current_thread;

        // Publish the wait before reading pending events: a sender that
        // interleaves from here on sees it and pends a resume.
        waiting_thread
            .current_wait_events
            .store(wait_events as *const _ as *mut _, Ordering::SeqCst);

        let all_pending = waiting_thread.pending_events.load(Ordering::SeqCst);

        if wait_events.should_resume(all_pending) {
            // Satisfied without suspending: take the events here and retract
            // the published wait.
            wait_events.consume_pending_events(waiting_thread);
            waiting_thread
                .current_wait_events
                .store(core::ptr::null_mut(), Ordering::SeqCst);
            return;
        }

        if !may_suspend {
            // Not satisfied, and not permitted to suspend: take nothing.
            // A partly matched `wait_all` keeps what it collected, and
            // `return_all` does not sweep up events it never waited for.
            wait_events.set_outcome(crate::events::WaitOutcome::WouldBlock);
            waiting_thread
                .current_wait_events
                .store(core::ptr::null_mut(), Ordering::SeqCst);
            return;
        }

        // Suspending: leave `pending_events` alone. A partially matched
        // `wait_all` must keep its collected events pending, because the wake
        // paths re-test the whole set. The waiter consumes in `finalize_wait`.
        //
        // Note: If there is a send_events call from ISR between the above
        // operations and blocking of the thread, then the ISR will put the
        // thread into pending resume queue, and the thread will be unblocked
        // when the preemption lock is released.

        let next = self.as_mut().pop_next_eligible(pkey);

        let blocked_thread = self.as_mut().switch_thread(pkey, next);
        self.as_mut().block_thread(pkey, blocked_thread, deadline);
    }
}
