//! Public execution-time API.
//!
//! Every core's CPU time is split between the thread it runs and its
//! interrupt handlers. A thread's CPU clock is read through
//! [`ThreadRef::execution_time`](crate::thread::ThreadRef::execution_time);
//! [`interrupt_clock`] is the core's aggregate interrupt time.
//!
//! Interrupt time runs from the kernel's entry boundary to its exit boundary
//! of every outermost interrupt. The kernel's syscall and service-call
//! handlers are interrupt handlers, so a thread's blocking calls and its
//! context switches are interrupt time. Everything else while a thread is
//! running is the thread's time: its own code, and the interrupt entry and
//! exit overhead outside the boundary — exception entry, dispatch, and a
//! nested interrupt taken in the gap between the boundary and the handler.
//! A thread accrues nothing while blocked or preempted.
//!
//! A thread built with
//! [`ThreadBuilder::monitor`](crate::thread::ThreadBuilder::monitor) is
//! monitored in windows of its own CPU time. The thread marks each window
//! with
//! [`restart_execution_time_monitor`](crate::thread::ThreadRef::restart_execution_time_monitor);
//! CPU before the first restart belongs to no window. When a window's CPU
//! reaches the budget, the events are sent once for that window; the
//! sending waits while the thread holds the preempt lock. The most CPU one
//! completed window consumed is
//! [`wcet`](crate::thread::ThreadRef::wcet).

use crate::kernel::hal::CoreId;
use crate::time::Duration;

/// Aggregate time spent in interrupt handlers on the calling core.
pub fn interrupt_clock() -> Duration {
    Duration::from_ticks(crate::kernel::execution_time::interrupt_clock_ticks(
        CoreId::current(),
    ))
}
