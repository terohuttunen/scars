//! Cooperative yield.
//!
//! [`yield_now`] re-queues the task, so the executor polls every other
//! ready task before polling it again.

use crate::task::task_and_executor;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Yield once. The first poll re-queues the task and notifies the
/// executor; the second poll completes. Polled only by a SCARS executor.
pub fn yield_now() -> YieldNow {
    YieldNow { yielded: false }
}

/// Future returned by [`yield_now`].
pub struct YieldNow {
    yielded: bool,
}

impl Future for YieldNow {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if this.yielded {
            Poll::Ready(())
        } else {
            this.yielded = true;
            let (task, executor) = task_and_executor(cx);
            executor.resume_task(task);
            executor.notify();
            Poll::Pending
        }
    }
}
