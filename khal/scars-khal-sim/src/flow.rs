use crate::Simulator;
use crate::context::{
    CURRENT_THREAD_CONTEXT, RUNNING_THREAD_CONTEXT, VirtualContext, VirtualTrap,
    current_thread_context,
};
use crate::error::SimulatorErrorKind;
use crate::signal::{ALARM_SIGNAL, INTERRUPT_SIGNAL, SYSCALL_SIGNAL};
use core::mem::MaybeUninit;
use core::sync::atomic::Ordering;
use scars_fault::*;
use scars_khal::*;

/// The memory of a thread stack, the simulator's
/// `CoreController::StackMemory`: `SIZE` bytes aligned to 16, the host
/// ABI's stack alignment.
#[repr(C, align(16))]
pub struct StackMemory<const SIZE: usize>([u8; SIZE]);

impl CoreController for Simulator {
    type StackMemory<const SIZE: usize> = StackMemory<SIZE>;
    /// `Context::init` writes nothing to the stack, and faults for a
    /// stack below the host's thread stack minimum.
    const MIN_STACK_SIZE: usize = 0;
    /// The least stack `pthread_attr_setstack` takes for a thread.
    const DEFAULT_IDLE_THREAD_STACK_SIZE: usize = libc::PTHREAD_STACK_MIN;
    type Context = VirtualContext;
    type HardwareError = SimulatorErrorKind;
    /// The service call's signal leaves the interrupt signal unmasked:
    /// every interrupt preempts it.
    const SERVICE_CALL_PRIORITY: Option<u8> = None;

    const NUM_CORES: usize = 1;

    #[inline(always)]
    fn current_core_id() -> u8 {
        0
    }

    #[inline(always)]
    fn pend_service_call_on(_core: u8) {
        <Self as CoreController>::pend_service_call()
    }

    unsafe fn start_first_thread(context: *mut Self::Context) -> ! {
        let mut wait_set = MaybeUninit::uninit();

        // Only the currently active RTOS thread should receive the
        // trap, virtual-interrupt, or alarm signals.
        unsafe {
            libc::sigemptyset(wait_set.as_mut_ptr());
            libc::sigaddset(wait_set.as_mut_ptr(), SYSCALL_SIGNAL);
            libc::sigaddset(wait_set.as_mut_ptr(), INTERRUPT_SIGNAL);
            libc::sigaddset(wait_set.as_mut_ptr(), ALARM_SIGNAL);
            libc::pthread_sigmask(
                libc::SIG_BLOCK,
                wait_set.as_mut_ptr(),
                core::ptr::null_mut(),
            );
        }

        CURRENT_THREAD_CONTEXT.store(context, Ordering::SeqCst);
        RUNNING_THREAD_CONTEXT.store(context, Ordering::SeqCst);

        unsafe { &*context }.resume();

        let mut sig = MaybeUninit::uninit();
        loop {
            // Signals SIGUSR1 and SIGALRM, which the RTOS threads use for traps and alarm
            // clock are blocked from this thread, and should always be handled by the
            // currently running RTOS thread.
            unsafe {
                libc::sigwait(wait_set.as_ptr(), sig.as_mut_ptr());
            }
        }
    }

    fn on_abort() -> ! {
        unsafe {
            libc::abort();
        }
    }

    fn on_exit(exit_code: i32) -> ! {
        unsafe {
            libc::exit(exit_code);
        }
    }

    fn on_fault(report: &FaultReport<'_, Self>) -> ! {
        scars_khal::fault::report(report);
        // SAFETY: `getpid` has no preconditions.
        defmt::error!("  simulator pid {=i32}", unsafe { libc::getpid() });

        unsafe {
            libc::exit(report.error.code().exit_code());
        }
    }

    #[inline(always)]
    fn on_idle() {
        unsafe {
            libc::sched_yield();
        }
    }

    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
        let mut trap = VirtualTrap::Syscall {
            id,
            args: [arg0, arg1, arg2],
            rval: 0,
        };

        let context = current_thread_context();

        if unsafe {
            libc::pthread_sigqueue(
                context.thread_id,
                SYSCALL_SIGNAL,
                libc::sigval {
                    sival_ptr: &mut trap as *mut VirtualTrap as *mut std::ffi::c_void,
                },
            )
        } != 0
        {
            fault!(SimulatorErrorKind::Unknown);
        }

        if let VirtualTrap::Syscall { rval, .. } = trap {
            rval
        } else {
            unreachable!()
        }
    }

    fn current_thread_context() -> *const VirtualContext {
        CURRENT_THREAD_CONTEXT.load(Ordering::SeqCst)
    }

    unsafe fn set_current_thread_context(context: *const VirtualContext) {
        CURRENT_THREAD_CONTEXT.store(context as *mut _, Ordering::SeqCst);
    }

    fn pend_service_call() {
        // Mark service call as pending using compare_exchange to avoid duplicate signals
        let sim = Self::instance();
        if sim
            .service_call_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            // The service call stands in for PendSV, which PRIMASK and
            // BASEPRI gate. A critical section or a raised threshold in
            // thread context defers it until `release_local_lock` or
            // `set_interrupt_threshold` drops the mask. Inside a signal
            // handler that blocks SYSCALL_SIGNAL the signal itself waits
            // for the handler to return, so it is sent.
            if Self::service_call_masked() && !service_call_signal_blocked() {
                sim.service_call_deferred.store(true, Ordering::Release);
                return;
            }
            send_service_call_signal();
        }
    }

    fn clear_service_call() {
        let sim = Self::instance();
        sim.service_call_pending.store(false, Ordering::Release);
        // Nothing pending, nothing deferred.
        sim.service_call_deferred.store(false, Ordering::Release);
    }
}

impl Simulator {
    /// Whether a service call pended now from thread context must wait:
    /// the critical section blocks every interrupt, and the service
    /// call has the lowest priority of all, so any threshold below
    /// "all deliverable" masks it too.
    pub(crate) fn service_call_masked() -> bool {
        let sim = Self::instance();
        !<Self as InterruptController>::interrupt_status()
            || sim.interrupt_controller.masks_service_call()
    }

    /// Whether a service call is pended and not yet taken by the
    /// service-call handler.
    pub(crate) fn service_call_pending() -> bool {
        Self::instance()
            .service_call_pending
            .load(Ordering::Acquire)
    }

    /// Defers the service call a trap delivers while the thread it
    /// interrupted masks it: the call stays pended, as PendSV under
    /// PRIMASK or BASEPRI, and `deliver_deferred_service_call` sends it
    /// once nothing masks it.
    pub(crate) fn defer_service_call() {
        Self::instance()
            .service_call_deferred
            .store(true, Ordering::Release);
    }

    /// Sends a service call deferred by `pend_service_call` or
    /// `defer_service_call` once nothing masks it. Called at each point
    /// that drops a mask.
    pub(crate) fn deliver_deferred_service_call() {
        let sim = Self::instance();
        if !Self::service_call_masked() && sim.service_call_deferred.swap(false, Ordering::AcqRel) {
            send_service_call_signal();
        }
    }
}

/// Queues the service-call trap to the running RTOS thread.
pub(crate) fn send_service_call_signal() {
    static TRAP: VirtualTrap = VirtualTrap::ServiceCall;
    unsafe {
        let context = current_thread_context();
        libc::pthread_sigqueue(
            context.thread_id,
            SYSCALL_SIGNAL,
            libc::sigval {
                sival_ptr: &TRAP as *const _ as *mut VirtualTrap as *mut std::ffi::c_void,
            },
        );
    }
}

/// Whether SYSCALL_SIGNAL is blocked in the calling thread's signal
/// mask: true inside the interrupt and syscall signal handlers, whose
/// masks hold it until they return.
fn service_call_signal_blocked() -> bool {
    let mut mask = MaybeUninit::uninit();
    unsafe {
        libc::pthread_sigmask(libc::SIG_BLOCK, core::ptr::null(), mask.as_mut_ptr());
        libc::sigismember(mask.as_ptr(), SYSCALL_SIGNAL) == 1
    }
}
