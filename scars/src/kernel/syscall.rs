#[cfg(feature = "multithreading")]
use crate::interrupt::in_interrupt;
use crate::kernel::hal;
#[cfg(feature = "multithreading")]
use crate::kernel::hal::syscall;
use crate::priority::Priority;
#[cfg(feature = "multithreading")]
use crate::time::{Duration, Instant};
use crate::{
    fault::{KernelPanic, kernel_panic},
    interrupt::{KernelInterruptHandlers, RawInterruptHandler, interrupt_context},
    kernel::scheduler::Scheduler,
};

#[cfg(feature = "multithreading")]
pub const SYSCALL_ID_YIELD: usize = 1;
#[cfg(feature = "multithreading")]
pub const SYSCALL_ID_TRY_WAIT_EVENT: usize = 2;
#[cfg(feature = "multithreading")]
pub const SYSCALL_ID_WAIT_EVENT: usize = 3;
#[cfg(feature = "multithreading")]
pub const SYSCALL_ID_WAIT_EVENT_UNTIL: usize = 4;
#[cfg(feature = "multithreading")]
pub const SYSCALL_ID_DELAY_UNTIL: usize = 5;

/// Raise `NotInThread` from an interrupt handler and
/// `BlockedUnderLock` with interrupts disabled or the threshold
/// raised, which a thread's interrupt ceiling raises; for a call that
/// may suspend, `IdleThreadBlocked` from the idle thread and
/// `BlockedUnderLock` also for a thread holding the preempt lock or a
/// thread ceiling (`Scheduler::check_may_block`).
/// Every wait, delay and yield checks its caller with this before its
/// syscall.
#[cfg(feature = "multithreading")]
fn check_wait_context(may_suspend: bool) {
    if may_suspend {
        Scheduler::check_may_block();
        return;
    }
    if in_interrupt() {
        crate::runtime_error!(RuntimeError::NotInThread);
    }
    if !hal::interrupt_status() || hal::get_interrupt_threshold().is_some() {
        crate::runtime_error!(RuntimeError::BlockedUnderLock);
    }
}

/// Switch to a ready thread at or above the calling thread's priority.
/// Thread only, with interrupts enabled, the threshold unmasked and no
/// preempt or ceiling lock held; raises `NotInThread` from an interrupt
/// handler, `IdleThreadBlocked` from the idle thread and
/// `BlockedUnderLock` otherwise.
#[cfg(feature = "multithreading")]
pub fn thread_yield() {
    check_wait_context(true);
    // SAFETY: `SYSCALL_ID_YIELD` takes no argument.
    let _ = unsafe { syscall(SYSCALL_ID_YIELD, 0, 0, 0) };
}

/// Wait for the events `wait_events` names. Thread only, with
/// interrupts enabled and the threshold unmasked, and, unless the wait
/// is `no_wait`, no preempt or ceiling lock held; raises `NotInThread`
/// from an interrupt handler, `IdleThreadBlocked` from the idle thread
/// unless the wait is `no_wait`, and `BlockedUnderLock` otherwise.
///
/// # Safety
/// `wait_events` points at a live `WaitEvents` that nothing else
/// references until the call returns.
#[cfg(feature = "multithreading")]
pub(crate) unsafe fn thread_wait_event(wait_events: *mut crate::WaitEvents) {
    // SAFETY: the caller's contract keeps `wait_events` live.
    check_wait_context(!unsafe { &*wait_events }.no_wait());
    // SAFETY: the wait id takes the `WaitEvents` alone, which the
    // caller's contract keeps live for the call.
    unsafe { syscall(SYSCALL_ID_WAIT_EVENT as usize, wait_events as usize, 0, 0) };
}

/// Test the wait without suspending, whatever the context's options
/// say. Checks its caller as `thread_wait_event` does.
///
/// # Safety
/// As [`thread_wait_event`].
#[cfg(feature = "multithreading")]
pub(crate) unsafe fn thread_try_wait_event(wait_events: *mut crate::WaitEvents) {
    check_wait_context(false);
    // SAFETY: as in `thread_wait_event`.
    unsafe { syscall(SYSCALL_ID_TRY_WAIT_EVENT, wait_events as usize, 0, 0) };
}

/// `thread_wait_event`, bounded by `deadline`.
///
/// # Safety
/// As [`thread_wait_event`].
#[cfg(feature = "multithreading")]
pub(crate) unsafe fn thread_wait_event_until(
    wait_events: *mut crate::WaitEvents,
    deadline: Instant,
) {
    // SAFETY: as in `thread_wait_event`.
    check_wait_context(!unsafe { &*wait_events }.no_wait());
    // SAFETY: the bounded wait id takes the `WaitEvents`, live as in
    // `thread_wait_event`, and the deadline's two halves.
    unsafe {
        syscall(
            SYSCALL_ID_WAIT_EVENT_UNTIL,
            wait_events as usize,
            (deadline.tick >> 32) as usize,
            deadline.tick as u32 as usize,
        )
    };
}

/// Block the calling thread for `duration`; see `delay_until`. A
/// duration past the clock's range blocks until its last instant.
#[cfg(feature = "multithreading")]
pub fn delay(duration: Duration) {
    let deadline = Instant::now().checked_add(duration);
    delay_until(deadline.unwrap_or(Instant::from_ticks(u64::MAX)))
}

/// Block the calling thread until `time`. Thread only, with interrupts
/// enabled, the threshold unmasked and no preempt or ceiling lock held;
/// raises `NotInThread` from an interrupt handler, `IdleThreadBlocked`
/// from the idle thread and `BlockedUnderLock` otherwise.
#[cfg(feature = "multithreading")]
pub fn delay_until(time: Instant) {
    check_wait_context(true);
    // SAFETY: the delay id takes the deadline's two halves.
    let _ = unsafe {
        syscall(
            SYSCALL_ID_DELAY_UNTIL,
            (time.tick >> 32) as usize,
            time.tick as u32 as usize,
            0,
        )
    };
}

/// Base priority of the syscall and service-call context: the khal's
/// `SERVICE_CALL_PRIORITY`. A service call below every interrupt
/// priority has a base above every thread and below every interrupt,
/// which maps to the threshold `None` it runs at.
const SERVICE_CALL_BASE_PRIORITY: Priority = match hal::SERVICE_CALL_PRIORITY {
    Some(priority) => Priority::interrupt(priority),
    None => Priority::THREAD_MAX,
};

/// Per-core syscall/service-call interrupt context. Each core runs
/// its own syscall handler under its own preempt and ceiling state, and
/// every erased key the handler takes is checked against its `core`.
static SYSCALL_INTERRUPT_HANDLERS: KernelInterruptHandlers =
    KernelInterruptHandlers::new(SERVICE_CALL_BASE_PRIORITY);

#[inline]
fn local_syscall_handler() -> *mut RawInterruptHandler {
    SYSCALL_INTERRUPT_HANDLERS.local()
}

#[unsafe(no_mangle)]
unsafe fn _kernel_syscall_handler(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
    let rval = 0;
    // The arguments are only read by the thread-only syscall arms.
    #[cfg(not(feature = "multithreading"))]
    let _ = (arg0, arg1, arg2);
    unsafe {
        interrupt_context(local_syscall_handler(), || -> () {
            match id {
                #[cfg(feature = "multithreading")]
                SYSCALL_ID_YIELD => {
                    Scheduler::yield_current_thread_isr();
                }
                #[cfg(feature = "multithreading")]
                SYSCALL_ID_TRY_WAIT_EVENT => {
                    let wait_events = arg0 as *mut crate::WaitEvents;
                    Scheduler::wait_current_thread_event_isr(wait_events, None, true);
                }
                #[cfg(feature = "multithreading")]
                SYSCALL_ID_WAIT_EVENT => {
                    let wait_events = arg0 as *mut crate::WaitEvents;
                    Scheduler::wait_current_thread_event_isr(wait_events, None, false);
                }
                #[cfg(feature = "multithreading")]
                SYSCALL_ID_WAIT_EVENT_UNTIL => {
                    let wait_events = arg0 as *mut crate::WaitEvents;
                    let deadline = Instant::from_ticks(
                        (u64::from(arg1 as u32) << 32) + u64::from(arg2 as u32),
                    );
                    Scheduler::wait_current_thread_event_isr(wait_events, Some(deadline), false);
                }
                #[cfg(feature = "multithreading")]
                SYSCALL_ID_DELAY_UNTIL => {
                    let deadline = Instant::from_ticks(
                        (u64::from(arg0 as u32) << 32) + u64::from(arg1 as u32),
                    );
                    Scheduler::delay_thread_until(deadline);
                }
                _ => kernel_panic(&KernelPanic::InvalidSyscall { id }),
            };
            // No tail-drain here: producers either pended PendSV
            // directly (preempt allowed) or the preempt-lock release
            // inside the syscall body did. The service call handler
            // runs on the next safe boundary (after this SVCall trap
            // returns) and drains there.
        });
    }
    rval
}

#[unsafe(no_mangle)]
pub(crate) unsafe fn _kernel_service_call_handler() {
    unsafe {
        // Anything that needs to be done within some context, i.e. anything that calls
        // context-aware functions, must be done within an interrupt context. Service call
        // is like an asynchronous syscall without any parameters or a return value. It
        // shares the same interrupt handler as syscall.
        interrupt_context(local_syscall_handler(), || {
            Scheduler::process_pending_work();
        });
    }
}
