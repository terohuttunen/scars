//! Timed suspension of a task.
//!
//! A [`Sleep`] parks the task on its executor's sleep queue until a
//! deadline. The executor reports the earliest deadline among its sleeping
//! tasks from each poll cycle, and is polled again when it is reached.

use super::raw_task::RawTask;
use crate::time::{Duration, Instant};
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Future that completes once `deadline` has passed.
///
/// Each poll before the deadline parks the task on the executor's sleep
/// queue with this deadline; a task already parked keeps the earlier of
/// its deadline and this one. Polled only by a SCARS executor.
pub struct Sleep {
    deadline: Instant,
}

impl Sleep {
    /// Sleep for `duration` from now. A duration past the clock's range
    /// sleeps until its last instant.
    pub fn sleep(duration: Duration) -> Sleep {
        let deadline = Instant::now().checked_add(duration);
        Sleep {
            deadline: deadline.unwrap_or(Instant::from_ticks(u64::MAX)),
        }
    }

    /// Sleep until `deadline`.
    pub fn sleep_until(deadline: Instant) -> Sleep {
        Sleep { deadline }
    }

    /// The instant the sleep completes at.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Whether the deadline has passed.
    pub fn is_elapsed(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<()> {
        let this = self.get_mut();
        let now = Instant::now();
        if now >= this.deadline {
            Poll::Ready(())
        } else {
            // SAFETY: the waker was built by `RawTask::waker`, so its data
            // is the polled task's control block, which is `'static`.
            let task = unsafe { &*(cx.waker().data() as *const RawTask) };
            // A polled task has been spawned, so its executor is installed.
            let raw_executor = task
                .get_executor()
                .expect("polled task has no executor")
                .raw();
            // SAFETY: a pool cell never moves.
            let pinned_task = unsafe { Pin::new_unchecked(task) };
            // SAFETY: the executor is `'static`, and this poll runs in its
            // context, which alone touches the sleep queue.
            let executor = unsafe { &*raw_executor };
            executor.task_sleep_until(pinned_task, this.deadline);
            Poll::Pending
        }
    }
}
