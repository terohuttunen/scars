//! The kernel's state on the faulting core, read for a fault report:
//! [`FaultState`] implements the khal's [`KernelState`] over the core's
//! scheduler, the context that raised the fault and the locks it holds.
//!
//! Every read is a plain load under no preempt lock, on the faulting core
//! with its interrupts masked. The core's kernel state is written only on
//! that core, and no writer runs while the fault path does, so a read races
//! no write; an update the faulting context began may be half applied.

use super::{
    CoreState, FaultContext, KernelState, LockKind, LockSnapshot, MAX_ENTRIES, PriorityInfo,
    ThreadSnapshot, ThreadState,
};
use crate::kernel::hal::{self, CoreId};
#[cfg(feature = "track-locks")]
use crate::kernel::lock_tracking::LockTracker;
use crate::kernel::scheduler::{ExecutionContext, Scheduler};
use crate::priority::Priority;
use crate::sync::lock::preempt_lock::is_preempt_allowed;
use crate::thread::{RawThread, ThreadExecutionState};
use scars_khal::ContextInfo;

/// The masking state of the calling core. `dispatch_fault` reads it ahead
/// of masking the core, so the report shows the state the fault was
/// raised under.
pub(super) fn core_state() -> CoreState {
    CoreState {
        core: CoreId::current().as_u8(),
        threshold: hal::get_interrupt_threshold(),
        preempt_locked: !is_preempt_allowed(),
        interrupt_lock_depth: hal::local_lock_depth(),
    }
}

/// The kernel's state on the faulting core, for one fault report.
pub(super) struct FaultState {
    /// The core's masking state when the fault was raised.
    core_state: CoreState,
}

impl FaultState {
    /// The state of the calling core, the faulting one, whose masking
    /// state `core_state` read.
    ///
    /// # Safety
    /// The caller is the fault path on the calling core, with the core's
    /// interrupts masked, and the state is read on that core alone.
    pub(super) unsafe fn new(core_state: CoreState) -> FaultState {
        FaultState { core_state }
    }
}

impl KernelState for FaultState {
    fn core_state(&self) -> CoreState {
        self.core_state
    }

    fn context(&self) -> FaultContext {
        if !Scheduler::is_initialized() {
            return FaultContext::Bootstrap;
        }
        match Scheduler::current_execution_context() {
            // SAFETY: `FaultState::new`'s contract: the fault path on the
            // thread's core, with its interrupts masked.
            ExecutionContext::Thread(thread) => FaultContext::Thread(unsafe { snapshot(&thread) }),
            ExecutionContext::Interrupt(interrupt) => {
                let event_handler = interrupt.current_event_handler.get();
                if event_handler.is_null() {
                    FaultContext::Interrupt {
                        number: interrupt.interrupt_number(),
                        base_priority: priority_info(interrupt.base_priority()),
                        active_priority: priority_info(interrupt.priority()),
                    }
                } else {
                    FaultContext::EventHandler {
                        interrupt: interrupt.interrupt_number(),
                        // SAFETY: a set `current_event_handler` points at
                        // the `'static` event handler running on the
                        // interrupt.
                        priority: priority_info(unsafe { (*event_handler).priority() }),
                    }
                }
            }
        }
    }

    fn held_locks(&self, f: &mut dyn FnMut(&LockSnapshot)) {
        if !Scheduler::is_initialized() {
            return;
        }
        // Each list walk takes at most `MAX_ENTRIES` entries, and the
        // report stops at `MAX_ENTRIES` in all.
        let mut remaining = MAX_ENTRIES;
        let mut report = |lock: LockSnapshot| {
            if remaining > 0 {
                remaining -= 1;
                f(&lock)
            }
        };
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(thread) => {
                // SAFETY: `FaultState::new`'s contract: the fault path on
                // the thread's core, with its interrupts masked.
                #[cfg(feature = "track-locks")]
                unsafe {
                    tracked_locks(&thread.lock_tracker, &mut report)
                };
                #[cfg(not(feature = "track-locks"))]
                {
                    // SAFETY: `FaultState::new`'s contract: the fault path
                    // on the thread's core, with its interrupts masked.
                    let nesting = unsafe { thread.fault_nesting_lock_priority() };
                    if let Some(ceiling) = nesting.priority() {
                        report(nesting_sections(ceiling));
                    }
                }
                #[cfg(feature = "raii-locks")]
                // SAFETY: `FaultState::new`'s contract: the fault path on
                // the thread's core, with its interrupts masked.
                for lock in unsafe { thread.fault_ceiling_locks() }
                    .cursor_front()
                    .take(MAX_ENTRIES)
                {
                    report(ceiling_lock(&lock))
                }
                #[cfg(feature = "priority-inheritance")]
                // SAFETY: `FaultState::new`'s contract: the fault path on
                // the thread's core, with its interrupts masked.
                for lock in unsafe { thread.fault_inheritance_locks() }
                    .cursor_front()
                    .take(MAX_ENTRIES)
                {
                    report(LockSnapshot {
                        kind: LockKind::Inheritance,
                        address: Some(&*lock as *const _ as usize),
                        ceiling: None,
                        #[cfg(feature = "track-locks")]
                        location: lock.location.get(),
                        #[cfg(not(feature = "track-locks"))]
                        location: None,
                    })
                }
            }
            ExecutionContext::Interrupt(interrupt) => {
                // SAFETY: `FaultState::new`'s contract: the fault path on
                // the handler's core, with its interrupts masked.
                #[cfg(feature = "track-locks")]
                unsafe {
                    tracked_locks(&interrupt.lock_tracker, &mut report)
                };
                #[cfg(not(feature = "track-locks"))]
                if let Some(ceiling) = interrupt.nesting_lock_priority().priority() {
                    report(nesting_sections(ceiling));
                }
                #[cfg(feature = "raii-locks")]
                // SAFETY: `FaultState::new`'s contract: the fault path in
                // the interrupt handler's context, which alone writes the
                // list; the list never moves out of the `'static` handler.
                for lock in unsafe { core::pin::Pin::new_unchecked(interrupt.owned_locks()) }
                    .cursor_front()
                    .take(MAX_ENTRIES)
                {
                    report(ceiling_lock(&lock))
                }
            }
        }
    }

    fn threads(&self, f: &mut dyn FnMut(&ThreadSnapshot)) {
        if !Scheduler::is_initialized() {
            return;
        }
        let mut report = |thread: &RawThread| {
            // SAFETY: as for the walk; a thread the scheduler holds is
            // attached.
            f(&unsafe { snapshot(thread) })
        };
        // SAFETY: `FaultState::new`'s contract: the fault path on the
        // core, with its interrupts masked, after its `start_on`.
        unsafe { Scheduler::fault_threads(MAX_ENTRIES, &mut report) }
    }
}

/// `thread` as the report shows it.
///
/// # Safety
/// The caller is the fault path on the thread's core, with the core's
/// interrupts masked, and the thread is attached.
unsafe fn snapshot(thread: &RawThread) -> ThreadSnapshot {
    // SAFETY: the caller's guarantee.
    let (active_priority, state) = unsafe { thread.fault_snapshot() };
    // SAFETY: `attach` writes the stack before the thread runs or is
    // queued, and the caller's thread is attached.
    let stack = unsafe { thread.stack.assume_init_ref() };
    let saved_pc = match state {
        ThreadExecutionState::Running => None,
        // SAFETY: `attach` initializes the context, and a thread not
        // running is switched out.
        _ => unsafe { thread.context.assume_init_ref().saved_pc() },
    };
    ThreadSnapshot {
        id: thread.thread_id,
        name: thread.name,
        base_priority: priority_info(thread.base_priority),
        active_priority: priority_info(active_priority),
        state: match state {
            ThreadExecutionState::Created => ThreadState::Created,
            ThreadExecutionState::Started => ThreadState::Started,
            ThreadExecutionState::Ready => ThreadState::Ready,
            ThreadExecutionState::Running => ThreadState::Running,
            ThreadExecutionState::Blocked => ThreadState::Blocked,
        },
        stack_start: stack.bottom_ptr() as usize - stack.size(),
        stack_size: stack.size(),
        stack_intact: stack.is_alive(),
        stack_peak: stack.peak_used(),
        saved_pc,
    }
}

fn priority_info(priority: Priority) -> PriorityInfo {
    match priority {
        Priority::Thread(level) => PriorityInfo::Thread(level),
        Priority::Interrupt(level) => PriorityInfo::Interrupt(level),
    }
}

/// The nesting ceiling sections a context holds, as one entry at
/// `ceiling`, the highest of them.
#[cfg(not(feature = "track-locks"))]
fn nesting_sections(ceiling: Priority) -> LockSnapshot {
    LockSnapshot {
        kind: LockKind::Nesting,
        address: None,
        ceiling: Some(priority_info(ceiling)),
        location: None,
    }
}

/// Reports the locks `tracker` tracks, in slot order, and an
/// `Unrecorded` entry for each held lock it has no room for.
///
/// # Safety
/// As [`LockTracker::for_each`].
#[cfg(feature = "track-locks")]
unsafe fn tracked_locks(tracker: &LockTracker, report: &mut dyn FnMut(LockSnapshot)) {
    // SAFETY: the caller's guarantee.
    let unrecorded = unsafe {
        tracker.for_each(&mut |lock| {
            report(LockSnapshot {
                kind: lock.kind,
                address: lock.address,
                ceiling: lock.ceiling.priority().map(priority_info),
                location: Some(lock.location),
            })
        })
    };
    for _ in 0..(unrecorded as usize).min(MAX_ENTRIES) {
        report(LockSnapshot {
            kind: LockKind::Unrecorded,
            address: None,
            ceiling: None,
            location: None,
        })
    }
}

#[cfg(feature = "raii-locks")]
fn ceiling_lock(lock: &crate::sync::RawCeilingLock) -> LockSnapshot {
    LockSnapshot {
        kind: LockKind::Ceiling,
        address: Some(lock as *const _ as usize),
        ceiling: Some(priority_info(lock.ceiling_priority)),
        #[cfg(feature = "track-locks")]
        location: lock.location.get(),
        #[cfg(not(feature = "track-locks"))]
        location: None,
    }
}
