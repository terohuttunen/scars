//! Faults: the errors the kernel does not return from.
//!
//! [`RuntimeError`] is a misuse of the kernel API, [`KernelError`] a
//! kernel invariant broken at runtime, and the khal's `HardwareError` a
//! processor fault. Each reaches `dispatch_fault`, which masks the core's
//! interrupts and runs the hook installed by [`set_fault_hook`]. Without
//! a hook it prepends the running context's frame ([`context`]) to the
//! [`FaultInfo`] and passes it to the khal's `CoreController::on_fault`,
//! which reports the fault and ends the run.
//!
//! A fault is raised from any context: a thread, an interrupt or event
//! handler, the idle thread and `init`, and before the scheduler runs.
//! It does not return to the context that raised it.
//!
//! The kernel's panic handler logs a panic's location and ends the run
//! with exit code 1 through the khal's `CoreController::on_exit`, without
//! running the hook or `on_fault`.

pub mod context;

use crate::kernel::hal;
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::sync::atomic::{AtomicPtr, Ordering};
use context::{BootstrapContext, InterruptContext, ThreadContext};
use core::panic::Location;
use scars_fault::fault_handler;
pub use scars_fault::{Fault, FaultContext, FaultContextNode, FaultInfo};

#[macro_export]
macro_rules! runtime_error {
    ($kind:expr) => {{
        #[allow(unused)]
        use $crate::fault::RuntimeError;
        $crate::fault::handle_runtime_error(&$kind);
    }};
}

#[derive(Fault)]
pub enum KernelError {
    /// Stack overflow
    #[fault("Stack overflow in thread {thread_name} with stack size {stack_size}")]
    StackOverflow {
        thread_name: &'static str,
        stack_size: usize,
    },
}

/// Runtime errors are errors that can happen at runtime, and are not
/// related to the kernel or hardware. They are caused by incorrect usage
/// of the kernel API by the application.
#[derive(Fault)]
pub enum RuntimeError {
    /// Attempt to block the idle thread, which must stay ready so the
    /// core always has a thread to run. Raised by every blocking wait
    /// and delay reached from the idle thread, `init` included.
    IdleThreadSuspend,

    /// Attempt to access mutex from a thread with higher than mutex ceiling
    /// priority.
    CeilingPriorityViolation,

    /// Attempt to release lock from different task than from where it was
    /// acquired.
    LockOwnerViolation,

    /// Tasks should never terminate
    TaskTerminated,

    /// Locks cannot be locked recursively
    RecursiveLock,

    /// Forbidden operation in interrupt handler
    InterruptHandlerViolation,

    /// An interrupt taken on a line with no handler attached: the line
    /// was enabled at the interrupt controller other than through an
    /// attached handler.
    #[fault("Interrupt {number} has no handler attached")]
    UnattachedInterrupt { number: u16 },

    /// Attempt to attach an interrupt handler to a line that has a
    /// handler attached on the handler's core.
    #[fault("Interrupt {number} already has a handler attached")]
    InterruptAlreadyAttached { number: u16 },

    /// Attempt to attach an interrupt handler to a line the khal
    /// dispatches to the kernel itself, one of
    /// `InterruptController::KERNEL_INTERRUPTS`.
    #[fault("Interrupt {number} is the kernel's")]
    KernelInterrupt { number: u16 },

    /// Attempt to block while holding the preempt lock, or to wait,
    /// delay or yield with interrupts disabled or an interrupt ceiling
    /// held. The preempt lock holds off the service call that commits a
    /// block, and disabled interrupts or an interrupt ceiling mask it; a
    /// thread switch away from their holder restores the incoming
    /// thread's threshold and interrupt enable, which admit the
    /// interrupts they mask.
    BlockingForbidden,

    /// An interrupt handler or an event handler returned holding a scoped
    /// ceiling lock, an interrupt lock or a spin lock: a guard it forgot
    /// or kept, or one that a task on an event-handler executor holds
    /// across an `.await` returning `Pending`. The return restores the
    /// threshold of the context the handler preempted, below a held
    /// ceiling, and an interrupt or spin lock leaves every interrupt
    /// masked with no context to release it.
    LockHeldAtHandlerReturn,

    /// Attempt to use ceiling locking in idle task
    IdleThreadCeilingLock,

    /// Attempt to lock an inheritance lock in the idle thread, and so in
    /// `init`. The idle thread is never queued, so a waiter's boost
    /// cannot raise it.
    #[cfg(feature = "priority-inheritance")]
    IdleThreadInheritanceLock,

    /// An async callee dropped an accepted rendezvous call before
    /// replying; its caller waits for a result nothing produces.
    #[cfg(feature = "async")]
    RendezvousAbandoned,

    /// Inheritance locks may not be acquired while holding any ceiling locks.
    #[cfg(feature = "priority-inheritance")]
    InheritanceLockNotAllowed,

    /// Ceiling locks may not be acquired while holding any inheritance
    /// locks. Mirror of [`RuntimeError::InheritanceLockNotAllowed`]:
    /// priority inheritance can boost the holder above the ceiling
    /// lock's ceiling, breaking the immediate-ceiling protocol's
    /// `priority <= ceiling` invariant, so the two protocols may not be
    /// held simultaneously.
    #[cfg(feature = "priority-inheritance")]
    CeilingLockNotAllowed,

    /// Attempt to access a thread or lock from a core other than the one
    /// it was bound to via its `CORE` const-generic parameter.
    WrongCore,

    /// Attempt to use an executor-bound async primitive from an executor
    /// other than the one it is bound to.
    #[cfg(feature = "async")]
    WrongExecutor,

    /// Attempt to poll a future that queues its task, such as `Sleep` or
    /// a `Notify` wait, with a waker other than a running task's, such as
    /// `Waker::noop()`, a waker a combinator built or a clone that
    /// outlived its task, or with a task's waker outside a poll cycle of
    /// that task's executor.
    ForeignWaker,

    /// Attempt to drive a thread executor from a thread other than the one
    /// that owns it.
    ExecutorOwnerViolation,

    /// Attempt to poll an executor from inside one of its own polls, such
    /// as `block_on` called from a task it is running.
    ExecutorReentered,

    /// Attempt to join a task on the thread executor the calling thread
    /// drives itself: the task cannot run while the thread waits for it.
    JoinOwnExecutor,

    /// A `Duration` or `Instant` operation whose result falls outside its
    /// type: a difference below zero, a sum, product or quotient past the
    /// type's range, a `Duration` divided by zero, or a float number of
    /// seconds or scale that is negative or NaN.
    TimeOverflow,
}

/// Report `error` through the fault path with the caller's location.
/// Any context.
#[track_caller]
pub fn handle_runtime_error(error: &dyn Fault) -> ! {
    let info = FaultInfo {
        error,
        location: Some(Location::caller()),
        context: None,
    };
    dispatch_fault(&info)
}

#[track_caller]
pub fn handle_kernel_error(error: &KernelError) -> ! {
    let info = FaultInfo {
        error,
        location: Some(Location::caller()),
        context: None,
    };
    dispatch_fault(&info)
}

#[unsafe(no_mangle)]
pub unsafe fn _hardware_exception_handler(error: &dyn Fault) -> ! {
    let info = FaultInfo {
        error,
        location: None,
        context: None,
    };
    dispatch_fault(&info)
}

/// Handler invoked in place of the platform fault entry. Diverges:
/// a fault is not resumable, so the hook must terminate.
pub type FaultHook = fn(&FaultInfo) -> !;

static FAULT_HOOK: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

/// Route faults to `hook` instead of the platform fault entry.
///
/// The hook runs before any running-context frame is attached, so it
/// sees `error` and `location` but not the thread/interrupt frame. It
/// runs in the faulting context with the core's interrupts masked.
/// Intended for a test that asserts a path faults, and for
/// application-level safe-state handling. Installing a hook that
/// itself faults recurses.
pub fn set_fault_hook(hook: FaultHook) {
    FAULT_HOOK.store(hook as *mut (), Ordering::Relaxed);
}

fn fault_hook() -> Option<FaultHook> {
    let hook = FAULT_HOOK.load(Ordering::Relaxed);
    if hook.is_null() {
        None
    } else {
        // SAFETY: only ever written by `set_fault_hook` from a
        // `FaultHook` fn pointer.
        Some(unsafe { core::mem::transmute::<*mut (), FaultHook>(hook) })
    }
}

/// Build the running-context frame for the current execution context
/// (thread / interrupt / pre-scheduler), prepend it to `info`, and
/// hand off to the platform fault entry.
///
/// Reads the thread's priority and state through
/// `RawThread::fault_snapshot`, without the preempt lock, because the
/// fault path must not take any preempt locks — the cells are written
/// under `CorePreemptLock`, but here we are heading to `-> !` and a
/// half-applied update is preferable to a deadlock.
///
/// Runs the hook and the platform fault entry with the core's
/// interrupts masked: no interrupt handler or thread switch on the core
/// runs during the report.
fn dispatch_fault(info: &FaultInfo) -> ! {
    // SAFETY: the fault path does not return, so the core switches no
    // thread with the lock held; no release pairs with this acquisition.
    unsafe { hal::acquire_local_lock() };

    if let Some(hook) = fault_hook() {
        hook(info)
    }

    if !Scheduler::is_initialized() {
        let ctx = BootstrapContext;
        let node = FaultContextNode {
            frame: &ctx,
            next: info.context,
        };
        let info = info.with_context(&node);
        hal::fault(&info)
    } else {
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(thread) => {
                // SAFETY: this is the fault path, in the thread's own
                // context.
                let (active_priority, state) = unsafe { thread.fault_snapshot() };
                let ctx = ThreadContext {
                    thread_id: thread.thread_id,
                    name: thread.name,
                    base_priority: thread.base_priority,
                    active_priority,
                    state,
                };
                let node = FaultContextNode {
                    frame: &ctx,
                    next: info.context,
                };
                let info = info.with_context(&node);
                hal::fault(&info)
            }
            ExecutionContext::Interrupt(irq) => {
                let ctx = InterruptContext {
                    irq_number: irq.interrupt_number(),
                    base_priority: irq.base_priority(),
                    active_priority: irq.priority(),
                };
                let node = FaultContextNode {
                    frame: &ctx,
                    next: info.context,
                };
                let info = info.with_context(&node);
                hal::fault(&info)
            }
        }
    }
}

/*
#[unsafe(no_mangle)]
fn _scars_default_user_exception_handler(_exception: Exception) {}

unsafe extern "Rust" {
    fn _user_exception_handler(exception: Exception);
}
    */

#[fault_handler]
fn handle_fault(info: &FaultInfo) -> ! {
    dispatch_fault(info)
}

#[cfg(not(any(feature = "khal-sim", feature = "khal-test")))]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    if let Some(location) = info.location() {
        defmt::error!("panic at {}:{}", location.file(), location.line());
    } else {
        defmt::error!("panic");
    }

    hal::exit(1)
}
