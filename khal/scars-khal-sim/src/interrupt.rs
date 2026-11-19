use crate::Simulator;
use crate::context::{VirtualTrap, running_thread_context};
use crate::error::SimulatorErrorKind;
use crate::signal::{
    ALARM_SIGNAL, INTERRUPT_SIGNAL, SYSCALL_SIGNAL, install_handler, queue_to_running,
};
use crate::timer::VirtualTimer;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use scars_fault::*;
use scars_khal::*;

pub const MAX_INTERRUPT_PRIORITY: u8 =
    <Simulator as InterruptController>::MAX_INTERRUPT_PRIORITY as u8;
pub const MAX_INTERRUPT: usize = <Simulator as InterruptController>::MAX_INTERRUPT_NUMBER;

const INITIAL_PRIORITY: AtomicU8 = AtomicU8::new(0);
const INITIAL_ENABLE: AtomicBool = AtomicBool::new(false);

pub(crate) static INTERRUPTS_ENABLED: AtomicBool = AtomicBool::new(false);

pub struct VirtualInterruptController {
    priority: [AtomicU8; MAX_INTERRUPT + 1],
    /// The threshold as the controller holds it: 0 masks nothing, and
    /// `t + 1` masks the priorities `t` and below.
    threshold: AtomicU8,
    enable: [AtomicBool; MAX_INTERRUPT + 1],
    /// Bit `n` set means IRQ `n` is pending.
    pending: AtomicU32,
    /// Signals masked by `acquire_local_lock`/`release_local_lock` to
    /// disable interrupt-like delivery during kernel critical sections.
    interrupt_sigmask: libc::sigset_t,
}

impl VirtualInterruptController {
    pub fn new() -> VirtualInterruptController {
        let mut interrupt_sigmask = MaybeUninit::uninit();
        unsafe {
            // Interrupt-like signals deferred during a kernel critical
            // section: the timer and virtual IRQs. SYSCALL_SIGNAL is
            // intentionally not included — syscalls and service calls
            // ride SIGUSR1 and continue to flow.
            if libc::sigemptyset(interrupt_sigmask.as_mut_ptr()) != 0
                || libc::sigaddset(interrupt_sigmask.as_mut_ptr(), ALARM_SIGNAL) != 0
                || libc::sigaddset(interrupt_sigmask.as_mut_ptr(), INTERRUPT_SIGNAL) != 0
            {
                fault!(SimulatorErrorKind::SignalMaskFailed {
                    signal: ALARM_SIGNAL
                });
            }

            // Syscall / service-call handler. Masks ALARM but not
            // itself — service calls must not re-enter syscalls.
            install_handler(SYSCALL_SIGNAL, &[ALARM_SIGNAL], 0);

            // Virtual-interrupt handler. The signal is blocked from the
            // handler's entry, as an interrupt masks interrupts on
            // exception entry; `claim_interrupt` unblocks it for the
            // handler body, so a higher-priority IRQ preempts a handler
            // that has raised the threshold, and `complete_interrupt`
            // blocks it again.
            //
            // SYSCALL_SIGNAL is also masked: on Cortex-M, PendSV
            // (which SYSCALL_SIGNAL stands in for) is gated by BASEPRI
            // while any IRQ is running, so pending the service call
            // from inside an IRQ handler does not cause an immediate
            // context switch — the bit waits for the IRQ to unwind.
            // Without masking here, `pthread_sigqueue(SYSCALL_SIGNAL)`
            // from inside the user IRQ handler would deliver nested,
            // letting the inner `trap_signal_handler` tail
            // context-switch out of the IRQ stack while kernel state
            // (held locks, etc.) is still in flux.
            install_handler(INTERRUPT_SIGNAL, &[ALARM_SIGNAL, SYSCALL_SIGNAL], 0);
        }
        VirtualInterruptController {
            priority: [INITIAL_PRIORITY; MAX_INTERRUPT + 1],
            // Reset state: nothing masked, as BASEPRI = 0 on Cortex-M.
            threshold: AtomicU8::new(0),
            enable: [INITIAL_ENABLE; MAX_INTERRUPT + 1],
            pending: AtomicU32::new(0),
            interrupt_sigmask: unsafe { interrupt_sigmask.assume_init() },
        }
    }

    /// Run the syscall or the service call `trap` delivers.
    /// `interrupts_enabled` is the interrupted thread's interrupt state:
    /// a service call that its critical section or the threshold masks
    /// is deferred to the drop of the mask.
    pub(crate) fn handle_trap(trap: &mut VirtualTrap, interrupts_enabled: bool) {
        match trap {
            &mut VirtualTrap::Syscall {
                ref id,
                ref args,
                ref mut rval,
            } => {
                *rval =
                    unsafe { Simulator::kernel_syscall_handler(*id, args[0], args[1], args[2]) };
            }
            VirtualTrap::ServiceCall => {
                if !interrupts_enabled
                    || Simulator::instance()
                        .interrupt_controller
                        .masks_service_call()
                {
                    Simulator::defer_service_call();
                    return;
                }
                Simulator::clear_service_call();
                unsafe {
                    Simulator::kernel_service_call_handler();
                }
            }
        }
    }

    /// INTERRUPT_SIGNAL handler body. Drains runnable virtual
    /// interrupts: each `kernel_interrupt_handler` call claims one
    /// IRQ (raising the threshold), dispatches it, and completes it
    /// (lowering the threshold back). The kernel-side handler is
    /// responsible for pending a service call if the IRQ left a
    /// reschedule queued.
    pub(crate) fn handle_interrupt() {
        while find_runnable().is_some() {
            unsafe { Simulator::kernel_interrupt_handler() };
        }
    }
}

pub struct InterruptClaim {
    interrupt_number: u16,
    /// The controller's threshold before the claim, in its encoding.
    restore_threshold: u8,
}

impl GetInterruptNumber for InterruptClaim {
    fn get_interrupt_number(&self) -> u16 {
        self.interrupt_number
    }
}

impl VirtualInterruptController {
    /// Whether the current threshold masks the service call, which has
    /// the lowest priority of all: every threshold that masks anything
    /// does.
    pub(crate) fn masks_service_call(&self) -> bool {
        self.threshold.load(Ordering::SeqCst) != 0
    }

    /// Whether the current threshold masks the kernel alarm, which has
    /// the lowest interrupt priority: every threshold that masks anything
    /// does.
    pub(crate) fn masks_alarm(&self) -> bool {
        self.threshold.load(Ordering::SeqCst) != 0
    }
}

/// Highest-priority enabled pending IRQ above the current threshold.
fn find_runnable() -> Option<u16> {
    let ic = &Simulator::instance().interrupt_controller;
    let pending = ic.pending.load(Ordering::SeqCst);
    let threshold = ic.threshold.load(Ordering::SeqCst);
    let mut best: Option<(u16, u8)> = None;
    let mut bits = pending;
    while bits != 0 {
        let i = bits.trailing_zeros() as usize;
        bits &= !(1u32 << i);
        if i > MAX_INTERRUPT {
            break;
        }
        if !ic.enable[i].load(Ordering::SeqCst) {
            continue;
        }
        let prio = ic.priority[i].load(Ordering::SeqCst);
        if prio < threshold {
            continue;
        }
        if best.is_none_or(|(_, p)| prio > p) {
            best = Some((i as u16, prio));
        }
    }
    best.map(|(i, _)| i)
}

/// Queue an `INTERRUPT_SIGNAL` to the current RTOS thread so the
/// signal handler drains the pending bitmap. Safe to call from any
/// pthread (RTOS thread, peripheral host thread, kernel context).
fn dispatch() {
    queue_to_running(INTERRUPT_SIGNAL);
}

/// Pend virtual interrupt `n`. If it's enabled and its priority is
/// above the current threshold, signal the running RTOS thread to
/// drain the pending bitmap. A spurious signal (race against threshold
/// rising) is harmless — the trap handler re-checks.
pub fn pend_interrupt(n: u16) {
    let ic = &Simulator::instance().interrupt_controller;
    let bit = 1u32 << (n as u32);
    ic.pending.fetch_or(bit, Ordering::SeqCst);
    if find_runnable().is_some() {
        dispatch();
    }
}

impl InterruptController for Simulator {
    const MAX_INTERRUPT_PRIORITY: usize = 7;
    const MAX_INTERRUPT_NUMBER: usize = 31;
    const KERNEL_INTERRUPTS: &'static [u16] = &[];
    type InterruptClaim = InterruptClaim;

    fn get_interrupt_priority(interrupt_number: u16) -> u8 {
        Self::instance().interrupt_controller.priority[interrupt_number as usize]
            .load(Ordering::SeqCst)
    }

    unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
        Self::instance().interrupt_controller.priority[interrupt_number as usize]
            .swap(prio, Ordering::SeqCst)
    }

    #[inline(always)]
    fn get_interrupt_threshold() -> Option<u8> {
        match Self::instance()
            .interrupt_controller
            .threshold
            .load(Ordering::SeqCst)
        {
            0 => None,
            threshold => Some(threshold - 1),
        }
    }

    #[inline(always)]
    unsafe fn set_interrupt_threshold(threshold: Option<u8>) {
        let sim = Self::instance();
        sim.interrupt_controller.threshold.store(
            threshold.map_or(0, |threshold| threshold + 1),
            Ordering::SeqCst,
        );
        // Lowering the threshold can expose previously masked pending
        // interrupts; re-dispatch if anything became runnable.
        if find_runnable().is_some() {
            dispatch();
        }
        Self::deliver_deferred_service_call();
        VirtualTimer::deliver_deferred_alarm();
    }

    unsafe fn claim_interrupt() -> InterruptClaim {
        // Called from the trap handler with signals disabled. Pick the
        // highest-priority runnable IRQ, clear its pending bit, raise
        // the threshold to that IRQ's priority, and re-enable the
        // interrupt signal so a higher-priority IRQ can preempt this
        // handler. The alarm stays held by the handler's `sa_mask`:
        // the kernel timer has the lowest interrupt priority, so it
        // preempts no IRQ handler.
        let interrupt_number = find_runnable().expect("claim_interrupt with no runnable IRQ");
        let ic = &Self::instance().interrupt_controller;
        ic.pending
            .fetch_and(!(1u32 << (interrupt_number as u32)), Ordering::SeqCst);
        let interrupt_prio = ic.priority[interrupt_number as usize].load(Ordering::SeqCst);
        let restore_threshold = ic.threshold.swap(interrupt_prio + 1, Ordering::SeqCst);
        INTERRUPTS_ENABLED.store(true, Ordering::SeqCst);
        unblock_interrupt_signals(false);
        Self::deliver_deferred_service_call();
        InterruptClaim {
            interrupt_number,
            restore_threshold,
        }
    }

    unsafe fn complete_interrupt(claim: InterruptClaim) {
        // `claim_interrupt` unblocked the interrupt signal for the
        // handler body. Block it again, with interrupts disabled as the
        // trap handler runs, before the threshold drops: a nested
        // interrupt then runs inside a handler body alone, bounded by
        // the priorities above the raised threshold, and the drain
        // loop's `find_runnable` and the claim that follows it see the
        // same pending IRQ. The trap handler's return restores the mask
        // of the interrupted context.
        block_interrupt_signal();
        INTERRUPTS_ENABLED.store(false, Ordering::SeqCst);
        Self::instance()
            .interrupt_controller
            .threshold
            .store(claim.restore_threshold, Ordering::SeqCst);
    }

    fn enable_interrupt(interrupt_number: u16) {
        Self::instance().interrupt_controller.enable[interrupt_number as usize]
            .store(true, Ordering::SeqCst);
        // Newly-enabled IRQ may already be pending.
        if find_runnable().is_some() {
            dispatch();
        }
    }

    fn disable_interrupt(interrupt_number: u16) {
        Self::instance().interrupt_controller.enable[interrupt_number as usize]
            .store(false, Ordering::SeqCst);
    }

    #[inline(always)]
    fn interrupt_status() -> bool {
        INTERRUPTS_ENABLED.load(Ordering::SeqCst)
    }

    unsafe fn acquire_local_lock() {
        let was_enabled = mask_interrupt_signals();
        let nesting = LOCAL_LOCK_DEPTH.load(Ordering::Relaxed);
        if nesting == 0 {
            LOCAL_LOCK_SAVED.store(was_enabled, Ordering::Relaxed);
        }
        LOCAL_LOCK_DEPTH.store(nesting + 1, Ordering::Relaxed);
    }

    unsafe fn release_local_lock() {
        let nesting = LOCAL_LOCK_DEPTH.load(Ordering::Relaxed);
        if nesting == 0 {
            panic!("release_local_lock without acquire_local_lock");
        }
        let nesting = nesting - 1;
        LOCAL_LOCK_DEPTH.store(nesting, Ordering::Relaxed);
        if nesting == 0 && LOCAL_LOCK_SAVED.load(Ordering::Relaxed) {
            INTERRUPTS_ENABLED.store(true, Ordering::SeqCst);
            unblock_interrupt_signals(!running_thread_context().alarm_held.get());
            Simulator::deliver_deferred_service_call();
        }
    }

    fn local_lock_depth() -> u32 {
        // Relaxed: written by the simulated core alone.
        LOCAL_LOCK_DEPTH.load(Ordering::Relaxed)
    }
}

/// Local-lock nesting of the simulated core, counted by `acquire_local_lock` and
/// `release_local_lock`. Read and written with the interrupt signals
/// blocked, so `Relaxed` suffices.
static LOCAL_LOCK_DEPTH: AtomicU32 = AtomicU32::new(0);

/// Whether interrupts were enabled at the outermost `acquire_local_lock`.
static LOCAL_LOCK_SAVED: AtomicBool = AtomicBool::new(false);

/// Clear `INTERRUPTS_ENABLED` and block the interrupt-like signals in
/// the calling thread's mask; `true` when they were enabled. Records
/// whether the alarm was held before, which the release keeps.
fn mask_interrupt_signals() -> bool {
    let old_state = INTERRUPTS_ENABLED.swap(false, Ordering::SeqCst);
    if old_state {
        let mut previous = MaybeUninit::uninit();
        unsafe {
            libc::pthread_sigmask(
                libc::SIG_BLOCK,
                &Simulator::instance().interrupt_controller.interrupt_sigmask,
                previous.as_mut_ptr(),
            );
        }
        // Inside a signal handler the alarm is held by the
        // handler's `sa_mask`; `release_local_lock` leaves it so,
        // since the handler returns to the mask it was entered
        // with.
        let alarm_held = unsafe { libc::sigismember(previous.as_ptr(), ALARM_SIGNAL) } == 1;
        running_thread_context().alarm_held.set(alarm_held);
    }
    old_state
}

/// Block `INTERRUPT_SIGNAL` in the calling thread's mask.
fn block_interrupt_signal() {
    let mut mask = MaybeUninit::uninit();
    unsafe {
        libc::sigemptyset(mask.as_mut_ptr());
        libc::sigaddset(mask.as_mut_ptr(), INTERRUPT_SIGNAL);
        libc::pthread_sigmask(libc::SIG_BLOCK, mask.as_ptr(), core::ptr::null_mut());
    }
}

/// Unblock `INTERRUPT_SIGNAL`, and `ALARM_SIGNAL` when `alarm` is set,
/// in the calling thread's mask.
fn unblock_interrupt_signals(alarm: bool) {
    let mut mask = MaybeUninit::uninit();
    unsafe {
        libc::sigemptyset(mask.as_mut_ptr());
        libc::sigaddset(mask.as_mut_ptr(), INTERRUPT_SIGNAL);
        if alarm {
            libc::sigaddset(mask.as_mut_ptr(), ALARM_SIGNAL);
        }
        libc::pthread_sigmask(libc::SIG_UNBLOCK, mask.as_ptr(), core::ptr::null_mut());
    }
}
