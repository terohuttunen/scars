//! Faults: the errors the kernel does not return from.
//!
//! [`RuntimeError`] is a misuse of the kernel API, [`KernelPanic`] a
//! kernel invariant broken at runtime, [`Panic`] a Rust panic, and the
//! khal's `HardwareError` a processor fault. Each reaches
//! `dispatch_fault`, which masks the core's
//! interrupts and runs the hook installed by [`set_fault_hook`]. Without
//! a hook it prepends the running context's frame ([`context`]) to the
//! [`FaultInfo`] and passes it to the khal's `CoreController::on_fault`,
//! which reports the fault and ends the run with the exit code of the
//! fault's [`FaultCode`].
//!
//! Every fault carries a [`FaultCode`]: its type's [`domain`] and its
//! number within the type. A `KernelPanic` or `RuntimeError` variant's
//! number is its discriminant, and the type has a constant of each
//! variant's code, such as [`RuntimeError::LOCK_NOT_OWNED`]. A fault hook
//! compares [`Fault::code`] against these.
//!
//! A fault is raised from any context: a thread, an interrupt or event
//! handler, the idle thread and `init`, and before the scheduler runs.
//! It does not return to the context that raised it.
//!
//! A panic reaches `dispatch_fault` as a [`Panic`] at the panic's
//! location: the kernel's panic handler raises it on a bare-metal khal,
//! and a hosted khal's panic hook raises it after printing the panic's
//! message.
//!
//! A fault raised on a core while `dispatch_fault` runs there, from the
//! hook or the khal's report, ends the run through
//! `CoreController::on_exit` with its exit code, and runs neither again.

pub mod context;

use crate::kernel::hal;
use crate::kernel::hal::{CoreId, NUM_CORES};
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use context::{BootstrapContext, InterruptContext, ThreadContext};
use core::panic::Location;
use scars_fault::fault_handler;
pub use scars_fault::{Fault, FaultCode, FaultContext, FaultContextNode, FaultInfo, Panic, domain};

#[macro_export]
macro_rules! runtime_error {
    ($kind:expr) => {{
        #[allow(unused)]
        use $crate::fault::RuntimeError;
        $crate::fault::runtime_error(&$kind);
    }};
}

/// A kernel invariant broken at runtime, through a kernel defect or a
/// corruption of kernel memory.
#[derive(Fault)]
#[fault(domain = scars_fault::domain::KERNEL_PANIC)]
#[repr(u16)]
pub enum KernelPanic {
    /// The stack canary of the thread switched out is overwritten.
    #[fault("Stack overflow in thread {thread_name} with stack size {stack_size}")]
    StackOverflow {
        thread_name: &'static str,
        stack_size: usize,
    } = 1,

    /// A node linked into an intrusive list it is linked into already,
    /// or pushed to an atomic queue that holds it or is taking it.
    NodeAlreadyLinked = 2,

    /// A node unlinked from a list it is not linked into: a removal, an
    /// ownership release, or a wait disarmed through a handle whose
    /// list does not hold the waiter's entry.
    NodeNotLinked = 3,

    /// A ceiling lock found owned by another context of its core. A
    /// context runs at most at a held ceiling's priority, so no other
    /// context that takes the lock runs while it is held.
    CeilingLockContended = 4,

    /// A syscall with an identifier the kernel does not define.
    #[fault("Invalid syscall {id}")]
    InvalidSyscall { id: usize } = 5,

    /// A thread reschedule with none of the block or yield kinds set.
    #[fault("Invalid reschedule kind {kind}")]
    InvalidRescheduleKind { kind: usize } = 6,

    /// The pending event drain run outside the service call's interrupt
    /// context.
    ServiceCallContext = 7,

    /// An interrupt claimed with a number above the khal's
    /// `MAX_INTERRUPT_NUMBER`.
    #[fault("Interrupt number {number} out of range")]
    InterruptNumberOutOfRange { number: u16 } = 8,

    /// An interrupt enabled through a handle whose handler is not
    /// attached. Only `attach` creates a handle.
    #[fault("Interrupt {number} enabled with no handler attached")]
    HandlerNotAttached { number: u16 } = 9,

    /// A thread started from a state other than `Created`. Only the
    /// thread builder's `start`, which consumes the builder, starts a
    /// thread.
    ThreadAlreadyStarted = 10,

    /// A task cell's lifecycle transition from a state other than
    /// `expected`; `found` is the state the cell holds.
    #[fault("Task state {found} where the transition requires {expected}")]
    TaskState { expected: u32, found: u32 } = 11,

    /// A `block_on` returned with its task's output not ready.
    BlockOnIncomplete = 12,

    /// A rendezvous result deposited with no accepted call in the slot.
    RendezvousState = 13,

    /// A `Notify` dropped with a waiter queued on its wait list. The
    /// waiter's entry points into the list.
    WaitListDropped = 14,

    /// A `OnceLock` found inside another context's initialization by a
    /// caller that holds its lock. The lock excludes every context of its
    /// core that takes it, and a core-typed lock raises `WrongCore` on
    /// another core.
    OnceLockContended = 15,
}

/// A misuse of the kernel API by the application, raised in the context
/// that made the call.
#[derive(Fault)]
#[fault(domain = scars_fault::domain::RUNTIME_ERROR)]
#[repr(u16)]
pub enum RuntimeError {
    /// A blocking wait or delay from the idle thread, `init` included.
    /// The idle thread stays ready so the core always has a thread to
    /// run.
    IdleThreadBlocked = 1,

    /// An operation that runs in a thread, called from an interrupt
    /// handler or an event handler.
    NotInThread = 2,

    /// A block while holding the preempt lock, or a wait, delay or yield
    /// with interrupts disabled or an interrupt ceiling held. The preempt
    /// lock holds off the service call that commits a block, and disabled
    /// interrupts or an interrupt ceiling mask it; a thread switch away
    /// from their holder restores the incoming thread's threshold and
    /// interrupt enable, which admit the interrupts they mask.
    BlockedUnderLock = 3,

    /// A ceiling lock taken by a context whose priority is above the
    /// lock's ceiling.
    CeilingBelowPriority = 4,

    /// A lock released by a context other than the one that holds it.
    LockNotOwned = 5,

    /// A lock taken by the context that holds it.
    LockAlreadyHeld = 6,

    /// An interrupt handler or an event handler returned holding a scoped
    /// ceiling lock, an interrupt lock or a spin lock: a guard it forgot
    /// or kept, or one that a task on an event-handler executor holds
    /// across an `.await` returning `Pending`. The return restores the
    /// threshold of the context the handler preempted, below a held
    /// ceiling, and an interrupt or spin lock leaves every interrupt
    /// masked with no context to release it.
    LockHeldAtHandlerReturn = 7,

    /// A ceiling lock taken in the idle thread, `init` included.
    IdleThreadCeilingLock = 8,

    /// An inheritance lock taken in the idle thread, `init` included. The
    /// idle thread is never queued, so a waiter's boost cannot raise it.
    #[cfg(feature = "priority-inheritance")]
    IdleThreadInheritanceLock = 9,

    /// An inheritance lock taken by a thread that holds a ceiling lock.
    #[cfg(feature = "priority-inheritance")]
    InheritanceLockUnderCeiling = 10,

    /// A ceiling lock taken by a thread that holds an inheritance lock.
    /// Priority inheritance can boost the holder above the ceiling lock's
    /// ceiling, which breaks the immediate ceiling protocol's
    /// `priority <= ceiling` invariant.
    #[cfg(feature = "priority-inheritance")]
    CeilingLockUnderInheritance = 11,

    /// An interrupt taken on a line with no handler attached: the line
    /// was enabled at the interrupt controller other than through an
    /// attached handler.
    #[fault("Interrupt {number} has no handler attached")]
    InterruptNotAttached { number: u16 } = 12,

    /// An interrupt handler attached to a line that has a handler
    /// attached on the handler's core.
    #[fault("Interrupt {number} already has a handler attached")]
    InterruptAlreadyAttached { number: u16 } = 13,

    /// An interrupt handler attached to a line the khal dispatches to the
    /// kernel itself, one of `InterruptController::KERNEL_INTERRUPTS`.
    #[fault("Interrupt {number} is reserved for the kernel")]
    InterruptReserved { number: u16 } = 14,

    /// A thread, lock or other core-bound object used from a core other
    /// than the one its `CORE` parameter names.
    WrongCore = 15,

    /// An executor-bound async primitive used from an executor other
    /// than the one it is bound to, or `WaitForEvents` polled on an
    /// executor without events.
    WrongExecutor = 16,

    /// A future that queues its task, such as `Sleep` or a `Notify`
    /// wait, polled with a waker other than a running task's, such as
    /// `Waker::noop()`, a waker a combinator built or a clone that
    /// outlived its task, or with a task's waker outside a poll cycle of
    /// that task's executor.
    WrongWaker = 17,

    /// A thread executor driven from a thread other than the one that
    /// owns it.
    WrongThread = 18,

    /// A thread claiming a `ThreadExecutor` while it polls another one.
    ThreadExecutorAlreadySet = 19,

    /// An executor polled from inside one of its own polls, such as
    /// `block_on` called from a task it is running.
    ExecutorReentered = 20,

    /// A `LocalExecutor` call from a context that has no executor.
    NoExecutor = 21,

    /// A join of a task on the thread executor the calling thread drives
    /// itself: the task cannot run while the thread waits for it.
    JoinOwnExecutor = 22,

    /// A `JoinHandle` polled or joined after its output was taken.
    PolledAfterCompletion = 23,

    /// An async callee dropped an accepted rendezvous call before
    /// replying; its caller waits for a result nothing produces.
    #[cfg(feature = "async")]
    RendezvousAbandoned = 24,

    /// A borrow that conflicts with one held on a `RefCell`,
    /// `PinRefCell`, `LockedRefCell` or local storage entry: a shared
    /// borrow while it is borrowed exclusively, an exclusive borrow or a
    /// `LocalStorage::remove` while it is borrowed, a shared borrow count
    /// past `isize::MAX`, or a `BorrowRef` dropped with no borrow held.
    BorrowConflict = 25,

    /// A local storage entry linked for a type the storage holds an entry
    /// of. Local storage is indexed by type.
    LocalStorageDuplicate = 26,

    /// A `Duration` or `Instant` operation whose result falls outside its
    /// type: a difference below zero, a sum, product or quotient past the
    /// type's range, a `Duration` divided by zero, or a float number of
    /// seconds or scale that is negative or NaN.
    TimeOverflow = 27,
}

/// Report `error` through the fault path with the caller's location.
/// Any context.
#[track_caller]
pub fn runtime_error(error: &dyn Fault) -> ! {
    let info = FaultInfo {
        error,
        location: Some(Location::caller()),
        context: None,
    };
    dispatch_fault(&info)
}

#[track_caller]
pub fn kernel_panic(error: &KernelPanic) -> ! {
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
/// application-level safe-state handling. A fault the hook raises ends
/// the run with its exit code and no report, as does a panic on a
/// bare-metal khal; a hosted khal's runtime aborts on a panic inside
/// its panic hook.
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

/// Per core, whether `dispatch_fault` runs on the core. Set by the core's
/// first fault and never cleared, since a fault does not return.
static FAULTING: [AtomicBool; NUM_CORES] = [const { AtomicBool::new(false) }; NUM_CORES];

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

    // Relaxed: only the core itself reads and writes its flag, with its
    // interrupts masked.
    if FAULTING[CoreId::current().as_usize()].swap(true, Ordering::Relaxed) {
        hal::exit(info.error.code().exit_code())
    }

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
    let info = FaultInfo {
        error: &Panic,
        location: info.location(),
        context: None,
    };
    dispatch_fault(&info)
}
