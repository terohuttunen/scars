//! Cooperative yield.
//!
//! [`yield_now`] wakes the task through its waker: a task waker re-queues
//! the task, so the executor polls every other ready task before polling
//! it again.

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Yield once. The first poll wakes the waker it is polled with; the
/// second poll completes.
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
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
