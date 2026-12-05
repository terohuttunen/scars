//! The fault report: the fault, where it was raised, and the kernel's
//! state on the faulting core.
//!
//! The kernel passes a [`FaultReport`] to its fault hook and then to
//! [`CoreController::on_fault`](crate::CoreController::on_fault). The
//! report's [`KernelState`] reads the kernel's structures in place when
//! queried, on the faulting core with its interrupts masked, and hands out
//! the plain-data values of this module. A list walk stops after
//! [`MAX_ENTRIES`] entries, so a corrupted list ends the walk and does not
//! loop. [`report`] writes the whole report through defmt.

use crate::{CoreController, Fault};
use core::panic::Location;

/// The bound on the entries one walk of [`KernelState::held_locks`] or
/// [`KernelState::threads`] reports.
pub const MAX_ENTRIES: usize = 256;

/// A fault on a core of khal `H` and the kernel's state on that core.
pub struct FaultReport<'a, H: CoreController + ?Sized> {
    /// The fault.
    pub error: &'a dyn Fault,
    /// The source location that raised the fault; `None` for a hardware
    /// fault.
    pub location: Option<&'a Location<'a>>,
    /// The khal's record of a processor fault, the same fault as `error`;
    /// `None` for a fault software raised.
    pub hardware: Option<&'a H::HardwareError>,
    /// The kernel's state on the faulting core.
    pub kernel: &'a dyn KernelState,
}

/// The kernel's state on the faulting core. Each call reads the kernel's
/// structures in place.
pub trait KernelState {
    /// The faulting core, its interrupt threshold and the core-wide locks,
    /// as they stood when the fault was raised.
    fn core_state(&self) -> CoreState;

    /// The context that raised the fault.
    fn context(&self) -> FaultContext;

    /// Calls `f` with each lock the faulting context holds: the locks the
    /// kernel tracks for the context, or without lock tracking one entry
    /// at the highest ceiling of its nesting ceiling sections, then its
    /// scoped ceiling locks by descending ceiling, then its inheritance
    /// locks. Stops after [`MAX_ENTRIES`]. The walk reads the context's
    /// lists of scoped ceiling and inheritance locks in place: `f` takes
    /// and releases none of those locks.
    fn held_locks(&self, f: &mut dyn FnMut(&LockSnapshot));

    /// Calls `f` with each thread of the faulting core: the running
    /// thread, the ready threads by descending priority, the blocked
    /// threads, and the idle thread. Reports none before the core's
    /// scheduler runs. Stops after [`MAX_ENTRIES`]. The walk reads the
    /// scheduler's queues in place: `f` starts, blocks and wakes no
    /// thread.
    fn threads(&self, f: &mut dyn FnMut(&ThreadSnapshot));
}

/// A thread or interrupt priority.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PriorityInfo {
    /// A thread priority.
    Thread(u8),
    /// An interrupt priority.
    Interrupt(u8),
}

/// The faulting core's masking state when the fault was raised.
#[derive(Clone, Copy, Debug)]
pub struct CoreState {
    /// The core's index.
    pub core: u8,
    /// The interrupt priority threshold; `None` with no interrupt masked
    /// by priority.
    pub threshold: Option<u8>,
    /// Whether a context of the core held its preempt lock.
    pub preempt_locked: bool,
    /// The nesting depth of the core's interrupt lock; 0 with interrupts
    /// enabled by it.
    pub interrupt_lock_depth: u32,
}

/// The context that raised a fault.
#[derive(Clone, Copy, Debug)]
pub enum FaultContext {
    /// Before the core's scheduler runs: the khal's startup and the
    /// kernel's initialization.
    Bootstrap,
    /// A thread, the idle thread and `init` included.
    Thread(ThreadSnapshot),
    /// An interrupt handler.
    Interrupt {
        /// The interrupt number.
        number: u16,
        /// The priority it is attached at.
        base_priority: PriorityInfo,
        /// Its priority, raised by the ceilings it holds.
        active_priority: PriorityInfo,
    },
    /// An event handler, run in the context of an interrupt handler.
    EventHandler {
        /// The number of the interrupt the event handler runs on.
        interrupt: u16,
        /// The event handler's priority.
        priority: PriorityInfo,
    },
}

/// The scheduling state of a thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThreadState {
    /// Created and not started.
    Created,
    /// Started and not yet scheduled.
    Started,
    /// Ready to run.
    Ready,
    /// Running on its core.
    Running,
    /// Waiting on a wait queue or a deadline.
    Blocked,
}

/// A thread of the faulting core.
#[derive(Clone, Copy, Debug)]
pub struct ThreadSnapshot {
    /// The thread's id.
    pub id: u32,
    /// The thread's name.
    pub name: &'static str,
    /// The priority the thread was created at.
    pub base_priority: PriorityInfo,
    /// The thread's priority, raised by the ceilings it holds and the
    /// priority it inherits.
    pub active_priority: PriorityInfo,
    /// The thread's scheduling state.
    pub state: ThreadState,
    /// The lowest address of the thread's stack.
    pub stack_start: usize,
    /// The size of the thread's stack, in bytes.
    pub stack_size: usize,
    /// Whether the canary below the stack holds its pattern; `false` after
    /// the stack overflowed it. `true` on a stack the khal checks, which
    /// has no canary: see `CoreController::STACK_GUARD_SIZE`.
    pub stack_intact: bool,
    /// The most bytes of the stack the thread has used.
    pub stack_peak: usize,
    /// The program counter the thread resumes at, from its saved context;
    /// `None` for the running thread, and where the khal keeps no saved
    /// program counter.
    pub saved_pc: Option<usize>,
}

/// The kind of a held lock.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LockKind {
    /// A nesting ceiling section. A kernel that records no held locks
    /// reports one entry for all of a context's sections, at the highest
    /// ceiling among them.
    Nesting,
    /// A scoped ceiling lock.
    Ceiling,
    /// A priority inheritance lock.
    Inheritance,
    /// A preempt lock section.
    Preempt,
    /// An interrupt lock section or guard.
    Interrupt,
    /// A spin lock guard.
    Spin,
    /// A lock the context holds that its lock tracker has no room to
    /// record.
    Unrecorded,
}

/// A lock the faulting context holds.
#[derive(Clone, Copy, Debug)]
pub struct LockSnapshot {
    /// The kind of lock.
    pub kind: LockKind,
    /// The lock's address; `None` for a section of a lock with no
    /// instance.
    pub address: Option<usize>,
    /// The lock's ceiling; `None` for a lock with no ceiling.
    pub ceiling: Option<PriorityInfo>,
    /// The call that took the lock, where the kernel records held locks.
    pub location: Option<&'static Location<'static>>,
}

#[cfg(feature = "defmt")]
mod format {
    use super::*;

    impl defmt::Format for PriorityInfo {
        fn format(&self, fmt: defmt::Formatter<'_>) {
            match self {
                PriorityInfo::Thread(level) => defmt::write!(fmt, "Thread({=u8})", level),
                PriorityInfo::Interrupt(level) => defmt::write!(fmt, "Interrupt({=u8})", level),
            }
        }
    }

    impl defmt::Format for ThreadState {
        fn format(&self, fmt: defmt::Formatter<'_>) {
            let state = match self {
                ThreadState::Created => "Created",
                ThreadState::Started => "Started",
                ThreadState::Ready => "Ready",
                ThreadState::Running => "Running",
                ThreadState::Blocked => "Blocked",
            };
            defmt::write!(fmt, "{=str}", state)
        }
    }

    impl defmt::Format for CoreState {
        fn format(&self, fmt: defmt::Formatter<'_>) {
            defmt::write!(fmt, "core {=u8}, threshold ", self.core);
            match self.threshold {
                Some(threshold) => defmt::write!(fmt, "Interrupt({=u8})", threshold),
                None => defmt::write!(fmt, "none"),
            }
            defmt::write!(
                fmt,
                ", preempt lock {=str}, interrupt lock depth {=u32}",
                if self.preempt_locked { "held" } else { "free" },
                self.interrupt_lock_depth
            )
        }
    }

    impl defmt::Format for ThreadSnapshot {
        fn format(&self, fmt: defmt::Formatter<'_>) {
            defmt::write!(
                fmt,
                "#{=u32} '{=str}' {}, priority {} (base {}), stack {=usize:#x}+{=usize} {=str}, peak {=usize}",
                self.id,
                self.name,
                self.state,
                self.active_priority,
                self.base_priority,
                self.stack_start,
                self.stack_size,
                if self.stack_intact {
                    "intact"
                } else {
                    "OVERFLOWED"
                },
                self.stack_peak
            );
            if let Some(pc) = self.saved_pc {
                defmt::write!(fmt, ", saved pc {=usize:#x}", pc);
            }
        }
    }

    impl defmt::Format for FaultContext {
        fn format(&self, fmt: defmt::Formatter<'_>) {
            match self {
                FaultContext::Bootstrap => defmt::write!(fmt, "startup, scheduler not running"),
                FaultContext::Thread(thread) => defmt::write!(fmt, "thread {}", thread),
                FaultContext::Interrupt {
                    number,
                    base_priority,
                    active_priority,
                } => defmt::write!(
                    fmt,
                    "interrupt {=u16}, priority {} (base {})",
                    number,
                    active_priority,
                    base_priority
                ),
                FaultContext::EventHandler {
                    interrupt,
                    priority,
                } => defmt::write!(
                    fmt,
                    "event handler on interrupt {=u16}, priority {}",
                    interrupt,
                    priority
                ),
            }
        }
    }

    impl defmt::Format for LockSnapshot {
        fn format(&self, fmt: defmt::Formatter<'_>) {
            let kind = match self.kind {
                LockKind::Nesting => "nesting ceiling section",
                LockKind::Ceiling => "ceiling lock",
                LockKind::Inheritance => "inheritance lock",
                LockKind::Preempt => "preempt lock section",
                LockKind::Interrupt => "interrupt lock",
                LockKind::Spin => "spin lock",
                LockKind::Unrecorded => "unrecorded lock",
            };
            defmt::write!(fmt, "{=str}", kind);
            if let Some(address) = self.address {
                defmt::write!(fmt, " @{=usize:#x}", address);
            }
            if let Some(ceiling) = self.ceiling {
                defmt::write!(fmt, ", ceiling {}", ceiling);
            }
            if let Some(location) = self.location {
                defmt::write!(fmt, ", at {=str}:{=u32}", location.file(), location.line());
            }
        }
    }
}

/// Writes `report` through defmt: the fault and its location, the core's
/// masking state, the faulting context, the locks it holds and the core's
/// threads.
#[cfg(feature = "defmt")]
pub fn report<H: CoreController + ?Sized>(report: &FaultReport<'_, H>) {
    match report.location {
        Some(location) => defmt::error!(
            "Fault at {=str}:{=u32}: {}",
            location.file(),
            location.line(),
            report.error
        ),
        None => defmt::error!("Fault: {}", report.error),
    }
    defmt::error!("  {}", report.kernel.core_state());
    defmt::error!("  in {}", report.kernel.context());
    defmt::error!("  locks held:");
    report
        .kernel
        .held_locks(&mut |lock| defmt::error!("    {}", lock));
    defmt::error!("  threads:");
    report
        .kernel
        .threads(&mut |thread| defmt::error!("    {}", thread));
}
