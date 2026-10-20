use crate::Simulator;
use crate::context::{
    RUNNING_THREAD_CONTEXT, VirtualContext, VirtualTrap, current_thread_context,
    running_thread_context,
};
use crate::error::SimulatorErrorKind;
use crate::flow::send_service_call_signal;
use crate::interrupt::{INTERRUPTS_ENABLED, VirtualInterruptController};
use crate::timer::VirtualTimer;
use core::mem::MaybeUninit;
use core::sync::atomic::Ordering;
use scars_fault::*;

/// Sent to the current RTOS thread on syscall or service call. The
/// `sival_ptr` carries a `&mut VirtualTrap`.
pub(crate) const SYSCALL_SIGNAL: libc::c_int = libc::SIGUSR1;

/// Sent to the current RTOS thread on virtual interrupt arrival. Has
/// no payload — the handler drains the pending bitmap. Carried on a
/// distinct signal so it can run with `SA_NODEFER` (nested IRQs)
/// without affecting reentry semantics for syscalls / service calls.
pub(crate) const INTERRUPT_SIGNAL: libc::c_int = libc::SIGUSR2;

/// Sent to the current RTOS thread on timer expiration.
pub(crate) const ALARM_SIGNAL: libc::c_int = libc::SIGALRM;

/// The clock the simulator uses for RTOS time and timeouts.
pub(crate) const SIMULATOR_CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;

/// Install `trap_signal_handler` for `signal`, additionally masking
/// every signal in `also_block` while the handler runs. `extra_flags`
/// is OR'd into `sa_flags` on top of the always-required
/// `SA_SIGINFO` and `SA_ONSTACK`, which runs the handler on the
/// thread's signal stack. Pass `SA_NODEFER` on signals whose handler
/// may re-enter itself (virtual-interrupt nesting).
pub(crate) unsafe fn install_handler(
    signal: libc::c_int,
    also_block: &[libc::c_int],
    extra_flags: libc::c_int,
) {
    unsafe {
        let mut mask = MaybeUninit::uninit();
        if libc::sigemptyset(mask.as_mut_ptr()) != 0 {
            fault!(SimulatorErrorKind::SignalMaskFailed { signal });
        }
        for &s in also_block {
            if libc::sigaddset(mask.as_mut_ptr(), s) != 0 {
                fault!(SimulatorErrorKind::SignalMaskFailed { signal: s });
            }
        }

        let sigaction = libc::sigaction {
            sa_sigaction: trap_signal_handler as *const () as libc::sighandler_t,
            sa_mask: mask.assume_init(),
            sa_flags: libc::SA_SIGINFO | libc::SA_ONSTACK | extra_flags,
            sa_restorer: None,
        };
        if libc::sigaction(signal, &sigaction, core::ptr::null_mut()) != 0 {
            fault!(SimulatorErrorKind::SignalHandlerFailed { signal });
        }
    }
}

/// Queue `sig`, an interrupt or alarm signal, to the running RTOS
/// thread. The thread running at the send may hand the core over
/// before the delivery; the send repeats until the running thread is
/// the one sent to, so the signal reaches the thread that executes. A
/// copy on a switched-out thread is delivered when it runs again and
/// finds nothing to handle. Any pthread.
pub(crate) fn queue_to_running(sig: libc::c_int) {
    loop {
        let context = running_thread_context();
        unsafe {
            libc::pthread_sigqueue(
                context.thread_id,
                sig,
                libc::sigval {
                    sival_ptr: core::ptr::null_mut(),
                },
            );
        }
        if core::ptr::eq(running_thread_context(), context) {
            return;
        }
    }
}

pub(crate) extern "C" fn trap_signal_handler(
    sig: libc::c_int,
    info: *const libc::siginfo_t,
    ucontext: *const libc::ucontext_t,
) {
    // An interrupt or alarm is queued to the RTOS thread running at the
    // send; a hand-over before the delivery leaves it on a switched-out
    // thread's pthread, which executes nothing. The running thread's
    // pthread alone handles it, so it is sent on, ahead of any change
    // to the core's state.
    if (sig == INTERRUPT_SIGNAL || sig == ALARM_SIGNAL)
        && unsafe { libc::pthread_self() } != running_thread_context().thread_id
    {
        queue_to_running(sig);
        return;
    }

    // thread that got interrupted by the signal
    let interrupted_context = current_thread_context();

    // Disable interrupts for the duration of the trap handling
    let restore_state = INTERRUPTS_ENABLED.swap(false, Ordering::SeqCst);

    match sig {
        // Syscall or service-call trap.
        SYSCALL_SIGNAL => {
            let trap = unsafe { &mut *((*info).si_value().sival_ptr as *mut VirtualTrap) };
            VirtualInterruptController::handle_trap(trap, restore_state);
        }
        // Virtual interrupt arrival. Drain the pending bitmap; the
        // payload (if any) is irrelevant.
        INTERRUPT_SIGNAL => {
            VirtualInterruptController::handle_interrupt();
        }
        // Virtual timer.
        ALARM_SIGNAL => {
            VirtualTimer::handle_alarm();
        }
        _ => fault!(SimulatorErrorKind::UnhandledException {
            exception_type: "Unknown signal"
        }),
    }

    // If the current thread has been changed by the trap handling,
    // resume the new current thread, and suspend the thread that was
    // interrupted.
    let context_to_resume = current_thread_context();
    if context_to_resume.thread_id != interrupted_context.thread_id {
        // A service call pended during this trap was queued to the
        // interrupted thread, whose handler mask holds the signal until
        // it runs again. PendSV is pended per core and runs after the
        // switch on whichever thread is current; send the signal to the
        // resumed thread so it does the same. The interrupted thread
        // runs its queued copy when it resumes, as a service call with
        // nothing pending.
        if Simulator::service_call_pending() {
            send_service_call_signal();
        }
        interrupted_context
            .stack_top_ptr
            .set(unsafe { (*ucontext).uc_stack.ss_sp as *const u8 });
        // The hand-over: from here the resumed thread handles the
        // interrupt and alarm signals. An alarm queued to this thread
        // before it is held by the handler mask until the thread runs
        // again, which that alarm may be what allows, so the resumed
        // thread takes it now; the held copy runs when this thread
        // resumes and finds nothing expired.
        RUNNING_THREAD_CONTEXT.store(
            context_to_resume as *const _ as *mut VirtualContext,
            Ordering::SeqCst,
        );
        let mut pending = MaybeUninit::uninit();
        unsafe {
            libc::sigpending(pending.as_mut_ptr());
            if libc::sigismember(pending.as_ptr(), ALARM_SIGNAL) == 1 {
                queue_to_running(ALARM_SIGNAL);
            }
        }
        context_to_resume.resume();
        interrupted_context.suspend();
    }

    // Restore interrupts enable state
    INTERRUPTS_ENABLED.store(restore_state, Ordering::SeqCst);
}
