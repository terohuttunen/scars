//! Waiting for events from a task.
//!
//! A [`WaitForEvents`] completes with events sent to the task's executor
//! through [`ExecutorHandle::send_events`](crate::task::ExecutorHandle::send_events).
//! Only an executor with an event source supports it; see
//! [`ExecutorHandle::supports_events`](crate::task::ExecutorHandle::supports_events).

use super::task_and_executor;
use crate::events::Events;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Future that completes once the waited events are pending on the task's
/// executor, and takes them.
///
/// [`any`](Self::any) completes with whichever of the waited events are
/// pending; [`all`](Self::all) completes only once every one of them is,
/// and takes the set in one atomic step. Each poll that finds nothing
/// re-queues the task, so the next poll cycle polls it again. A poll with
/// a waker other than a running task's, or outside a poll cycle of that
/// task's executor, raises `WrongWaker`, and a poll on an executor
/// without an event source raises `WrongExecutor`.
///
/// # Example
///
/// ```ignore
/// const BUTTON_EVENT: Events = 1 << 0;
///
/// // In async task:
/// loop {
///     let events = WaitForEvents::new(BUTTON_EVENT).await;
///     // Handle button press
/// }
///
/// // In interrupt handler:
/// executor_handle.send_events(BUTTON_EVENT);
/// ```
pub struct WaitForEvents {
    /// The waited set.
    events: Events,
    /// `true` completes on any waited event, `false` on all of them.
    wait_any: bool,
}

impl WaitForEvents {
    /// Wait for any of `events`.
    pub fn new(events: Events) -> WaitForEvents {
        WaitForEvents {
            events,
            wait_any: true,
        }
    }

    /// Wait for all of `events`.
    pub fn all(events: Events) -> WaitForEvents {
        WaitForEvents {
            events,
            wait_any: false,
        }
    }

    /// Wait for any of `events`.
    pub fn any(events: Events) -> WaitForEvents {
        Self::new(events)
    }
}

impl Future for WaitForEvents {
    type Output = Events;

    fn poll(self: Pin<&mut Self>, cx: &mut Context) -> Poll<Events> {
        let (task, executor) = task_and_executor(cx);

        if !executor.supports_events() {
            crate::runtime_error!(RuntimeError::WrongExecutor);
        }

        // One atomic step in either mode: `any` takes whatever of the set
        // is pending, `all` takes the set only when it is complete.
        let consumed = if self.wait_any {
            executor.consume_events(self.events)
        } else if executor.consume_all_events(self.events) {
            self.events
        } else {
            0
        };

        if consumed != 0 {
            Poll::Ready(consumed)
        } else {
            executor.resume_task(task);
            Poll::Pending
        }
    }
}
