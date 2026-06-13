use crate::abort;
use crate::kernel::fault_context::{BootstrapContext, InterruptContext, ThreadContext};
use crate::kernel::hal::{self, Context, HardwareFault};
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::printkln;
use core::panic::{Location, PanicInfo};
use scars_fault::{Fault, FaultContextNode, FaultInfo, fault_handler};
use scars_khal::CoreController;

#[macro_export]
macro_rules! runtime_error {
    ($kind:expr) => {{
        #[allow(unused)]
        use $crate::kernel::exception::RuntimeError;
        $crate::kernel::syscall::runtime_error(&$kind);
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
    /// Idle task may not suspend, because it has to be always ready to run.
    /// Some task must always be able to run if others are suspended.
    IdleTaskSuspend,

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

    BlockingForbidden,

    /// Attempt to use ceiling locking in idle task
    IdleThreadCeilingLock,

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
}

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
pub unsafe fn _hardware_exception_handler(error: &HardwareFault) -> ! {
    let info = FaultInfo {
        error,
        location: None,
        context: None,
    };
    dispatch_fault(&info)
}

/// Build the running-context frame for the current execution context
/// (thread / interrupt / pre-scheduler), prepend it to `info`, and
/// hand off to the platform fault entry.
///
/// Reads `LockedCell` thread fields via `as_ptr` because the fault
/// path must not take any preempt locks — the cells are written under
/// `CorePreemptLock`, but here we are heading to `-> !` and a torn read is
/// preferable to a deadlock.
fn dispatch_fault(info: &FaultInfo) -> ! {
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
                let ctx = ThreadContext {
                    thread_id: thread.thread_id,
                    name: thread.name,
                    base_priority: thread.base_priority,
                    active_priority: unsafe { *thread.priority.as_ptr() },
                    state: unsafe { *thread.state.as_ptr() },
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
fn panic(info: &PanicInfo) -> ! {
    if let Some(location) = info.location() {
        defmt::error!("panic at {}:{}", location.file(), location.line());
    } else {
        defmt::error!("panic");
    }

    hal::exit(1)
}
