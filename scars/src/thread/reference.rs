use super::RawThread;
use crate::events::EXECUTOR_WAKEUP_EVENT;
use crate::events::sender::{EventReceiver, EventSender};
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::priority::Priority;
use core::pin::Pin;
use core::task::{RawWaker, RawWakerVTable, Waker};

/// A thread, which lives in a static and never moves. Copies compare
/// equal when they name the same thread.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct ThreadRef(&'static RawThread);

impl ThreadRef {
    fn new_from_pin(thread: Pin<&'static RawThread>) -> ThreadRef {
        ThreadRef(thread.get_ref())
    }

    pub(crate) fn new(thread: &'static RawThread) -> ThreadRef {
        ThreadRef(thread)
    }

    /// # Safety
    /// `ptr` is the address a `ThreadRef` holds.
    pub(crate) unsafe fn from_ptr(ptr: *const RawThread) -> ThreadRef {
        // SAFETY: the caller's guarantee: a `ThreadRef`'s thread is
        // `'static` and changes only through its cells.
        ThreadRef(unsafe { &*ptr })
    }

    pub fn name(&self) -> &'static str {
        self.0.name
    }

    pub fn send_events(&self, event: u32) {
        self.0.send_events(event)
    }

    /// A waker that resumes this thread by sending it
    /// [`EXECUTOR_WAKEUP_EVENT`].
    pub fn waker(&self) -> Waker {
        let data = self.0 as *const RawThread as *const ();
        // SAFETY: the vtable's functions take `data` as the address this
        // `ThreadRef` holds; clone and drop hold no resource.
        unsafe { Waker::from_raw(RawWaker::new(data, &Self::WAKER_VTABLE)) }
    }

    const WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(
        Self::waker_clone,
        Self::waker_wake,
        Self::waker_wake,
        Self::waker_drop,
    );

    fn waker_clone(data: *const ()) -> RawWaker {
        RawWaker::new(data, &Self::WAKER_VTABLE)
    }

    fn waker_wake(data: *const ()) {
        // SAFETY: `waker` makes `data` the address its `ThreadRef` holds.
        unsafe { ThreadRef::from_ptr(data as *const RawThread) }.send_events(EXECUTOR_WAKEUP_EVENT);
    }

    fn waker_drop(_data: *const ()) {}

    /// Get a cheap, copyable sender that delivers events to this thread.
    pub fn sender(&self) -> EventSender {
        self.0.sender()
    }

    pub fn base_priority(&self) -> Priority {
        self.0.base_priority
    }

    /// The most bytes of its stack the thread has used, from the paint
    /// `Stack::init` left at the stack's low end. A word written with the
    /// paint's value at the deepest point counts as unused. O(n) in the
    /// unused bytes. Any context; for a thread running on another core, a
    /// best-effort reading of a stack the thread writes concurrently.
    pub fn stack_peak(&self) -> usize {
        // SAFETY: a `ThreadRef` names an attached thread, and `attach`
        // writes the stack.
        unsafe { self.0.stack.assume_init_ref() }.peak_used()
    }

    /// Accumulated CPU time consumed by this thread; see
    /// [`time::execution_time`](crate::time::execution_time) for what
    /// counts.
    ///
    /// For the thread currently running on the calling core the in-progress
    /// run-slice is included; for any other thread the value is current as
    /// of the last time it stopped running.
    #[cfg(feature = "execution-time")]
    pub fn execution_time(&self) -> crate::time::Duration {
        self.0.effective_execution_time()
    }

    /// Start a new monitoring window: the open one closes into
    /// [`wcet`](Self::wcet), the budget applies afresh. See
    /// [`time::execution_time`](crate::time::execution_time). Thread context on the
    /// thread's core; raises [`WrongCore`](crate::fault::RuntimeError::WrongCore)
    /// or
    /// [`NotInThread`](crate::fault::RuntimeError::NotInThread)
    /// otherwise.
    #[cfg(feature = "execution-time-monitor")]
    pub fn restart_execution_time_monitor(&self) {
        Pin::static_ref(self.0).restart_monitor();
    }

    /// Close the open monitoring window into [`wcet`](Self::wcet) and stop
    /// monitoring. Thread context on the
    /// thread's core; raises [`WrongCore`](crate::fault::RuntimeError::WrongCore)
    /// or
    /// [`NotInThread`](crate::fault::RuntimeError::NotInThread)
    /// otherwise.
    #[cfg(feature = "execution-time-monitor")]
    pub fn cancel_execution_time_monitor(&self) {
        Pin::static_ref(self.0).cancel_monitor();
    }

    /// The most CPU time this thread consumed in one completed monitoring
    /// window; zero before the first. Thread context on the
    /// thread's core; raises [`WrongCore`](crate::fault::RuntimeError::WrongCore)
    /// or
    /// [`NotInThread`](crate::fault::RuntimeError::NotInThread)
    /// otherwise.
    #[cfg(feature = "execution-time-monitor")]
    pub fn wcet(&self) -> crate::time::Duration {
        crate::sync::CorePreemptLock::with(|pkey| self.0.monitor_wcet(pkey))
    }

    /// Clear [`wcet`](Self::wcet). Thread context on the
    /// thread's core; raises [`WrongCore`](crate::fault::RuntimeError::WrongCore)
    /// or
    /// [`NotInThread`](crate::fault::RuntimeError::NotInThread)
    /// otherwise.
    #[cfg(feature = "execution-time-monitor")]
    pub fn reset_wcet(&self) {
        Pin::static_ref(self.0).reset_monitor_wcet();
    }

    #[allow(dead_code)]
    pub(crate) fn as_ref(&self) -> &'static RawThread {
        self.0
    }

    /// The calling thread. Raises `RuntimeError::NotInThread` from an
    /// interrupt handler or an event handler.
    pub fn current() -> ThreadRef {
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(ctx) => ThreadRef::new_from_pin(ctx),
            ExecutionContext::Interrupt(_) => {
                crate::runtime_error!(RuntimeError::NotInThread);
            }
        }
    }
}

impl PartialEq for ThreadRef {
    fn eq(&self, other: &ThreadRef) -> bool {
        core::ptr::eq(self.0, other.0)
    }
}

impl Eq for ThreadRef {}
