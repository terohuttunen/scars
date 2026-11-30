//! SCARS: a fixed-priority preemptive real-time kernel.
//!
//! The kernel runs threads, interrupt handlers and event handlers under
//! one priority model, and polls async tasks on executors bound to a
//! thread or an event handler. Every kernel object is a `static` built by
//! a `const fn new`: its `init` claims it once at runtime and returns a
//! builder, whose `attach` installs a closure that captures from the
//! scope of the call. The repository's README is the guide to the kernel:
//! <https://github.com/terohuttunen/scars/>.
//!
//! # Program entry
//!
//! `#[scars::init]` marks the function the kernel calls once, in the
//! default core's idle thread, after the khal brings up the hardware. It
//! runs at the idle thread's priority, so a thread it starts preempts it
//! at once, and it must not block: a blocking call raises
//! [`RuntimeError::IdleThreadBlocked`](fault::RuntimeError::IdleThreadBlocked).
//!
//! # Priorities
//!
//! [`Priority::thread`] and [`Priority::interrupt`] name the two ranges,
//! and every interrupt priority ranks above every thread priority.
//! `Thread(0)` is the idle thread's. Interrupt priorities run from 0, the
//! kernel's level, which the alarm and the service call share, to the
//! khal's `MAX_INTERRUPT_PRIORITY`. A thread, handler or ceiling outside
//! these ranges fails to compile.
//!
//! # Execution contexts
//!
//! | Context | Priority | May block | Locks it may take |
//! | --- | --- | --- | --- |
//! | Idle thread and `init` | `Thread(0)` | no | interrupt, preempt |
//! | Thread | its own | outside ceiling-lock sections, interrupt locks and the preempt lock | all |
//! | Interrupt handler | its own interrupt priority | no | interrupt, ceiling at or above its priority, spin |
//! | Event handler | its own interrupt priority | no | as an interrupt handler |
//! | Task | its executor's context | through `.await` alone | its executor's context's |
//!
//! A blocking call outside these bounds raises a
//! [`RuntimeError`](fault::RuntimeError): `IdleThreadBlocked` from the
//! idle thread, `NotInThread` from a handler, `BlockedUnderLock` from a
//! thread holding a ceiling lock, an interrupt lock or the preempt lock.
//! A thread raises `IdleThreadBlocked` and `BlockedUnderLock` on entry
//! to the call, whether or not the call would block; a condition
//! variable's `wait_while` checks each wait its condition calls for,
//! past the mutex's release.
//!
//! # Modules
//!
//! - [`thread`]: [`Thread`], its builder and [`ThreadRef`]; a thread's
//!   stack is a [`Stack`].
//! - [`interrupt`]: hardware interrupt handlers,
//!   [`InterruptHandler`](interrupt::InterruptHandler).
//! - [`events`]: [`Events`], event handlers
//!   ([`EventHandler`](events::EventHandler)), senders and the thread-side
//!   [`WaitEvents`].
//! - [`sync`]: the per-core locks of [`sync::lock`], mutexes, condition
//!   variables, channels, semaphores, notifies, rendezvous and the async
//!   primitives.
//! - [`cell`]: cells keyed by a lock's key,
//!   [`LockedCell`](cell::LockedCell) and
//!   [`LockedRefCell`](cell::LockedRefCell).
//! - [`task`]: executors, task cells ([`TaskPool`](task::TaskPool),
//!   [`TaskSet`](task::TaskSet)), join handles and futures.
//! - [`timer`]: [`TimerSet`](timer::TimerSet), several timers on one
//!   kernel timer and event handler.
//! - [`time`]: [`Instant`] and [`Duration`] on the khal's monotonic clock.
//! - [`local`]: per-context storage and storage groups.
//! - [`priority`]: [`Priority`].
//! - [`fault`]: [`RuntimeError`](fault::RuntimeError),
//!   [`set_fault_hook`] and the frames a fault report carries.
//! - [`kernel`]: the [`Scheduler`] and [`EventTimer`].
//!
//! # Features
//!
//! - `multithreading` (default): threads and blocking calls. Without it
//!   the kernel runs the idle thread, interrupt handlers and event
//!   handlers.
//! - `priority-inheritance` (default): `InheritanceLock` and `Mutex`.
//! - `raii-locks` (default): guard-form locking, the mutex aliases,
//!   condition variables and scoped ceiling-lock guards.
//! - `async` (default): executors, tasks and the async primitives.
//! - `multi-core`: a scheduler per core.
//! - `execution-time`: per-thread CPU clocks and the interrupt clock.
//! - `execution-time-monitor`: per-thread CPU budgets.
//! - `tracing`: the kernel's trace hooks.
//! - `codes`: faults carry their codes and no messages.
//! - `track-locks`: for debugging locks. Each context records the nesting
//!   ceiling, preempt and interrupt lock sections, interrupt lock guards
//!   and spin lock guards it holds, and each scoped ceiling and inheritance
//!   lock the call that took it. The fault report lists the faulting
//!   context's locks with the call that took each: for a lock a [`sync`]
//!   primitive takes, the call into the primitive, and for one an `async`
//!   method or the drop of its future takes, the primitive's own line.
//!   Each acquisition and release updates the record.
//! - `chip-*` and `khal-*`: the khal, one per chip or chip family.
#![no_std]
#![feature(adt_const_params)]
#![cfg_attr(test, no_main)]
#![feature(custom_test_frameworks)]
#![test_runner(scars_test::test_runner)]
#![feature(type_alias_impl_trait)]
// `#[doc(fake_variadic)]` on the tuple impls, see `tuple`; rustdoc alone.
#![cfg_attr(doc, feature(rustdoc_internals), allow(internal_features))]
#![reexport_test_harness_main = "test_main"]
// Miri looks for a Rust entry point in the crate it interprets; the test
// harness is `no_main` and boots through the HAL's `main` symbol.
#[cfg(all(test, miri))]
#[unsafe(no_mangle)]
fn miri_start(_argc: isize, _argv: *const *const u8) -> isize {
    // SAFETY: Miri enters here once, on the one core of the test khal,
    // whose state is const-initialized.
    unsafe { crate::kernel::_start_kernel() }
}

#[macro_use]
pub mod kernel;
pub mod api;
pub mod cell;
pub mod events;
pub mod fault;
pub mod interrupt;
pub mod local;
pub mod priority;
pub mod sync;
pub mod task;
pub mod thread;
pub mod time;
pub mod timer;
pub(crate) mod tuple;

// `raii-locks` and `priority-inheritance` each enable `multithreading`
// via a Cargo dependency edge (see `Cargo.toml`), so they can never be
// active without it. `multi-core` is independent (per-core idle threads
// do not context-switch), so it does not imply `multithreading`.
extern crate self as scars;

pub use fault::FaultReport;
pub use scars_fault::{Fault, FaultCode, FaultInfo};
pub use scars_macros::*;

pub use events::{AtomicEvents, EXECUTOR_WAKEUP_EVENT, EventOptions, Events};
#[cfg(feature = "multithreading")]
pub use events::{TryWaitError, WaitEvents, WaitTimeoutError};
pub use fault::set_fault_hook;
pub use kernel::abort::abort;
pub use kernel::hal::kernel_hal as khal;
pub use kernel::hal::kernel_hal::println;
pub use kernel::hal::pac;
pub use kernel::hal::{CoreId, CoreToken, NUM_CORES, clock_ticks};
pub use kernel::scheduler::{EventTimer, Scheduler};
pub use kernel::stack::Stack;
pub use priority::{AnyPriority, Priority};
pub use static_cell;
#[cfg(feature = "multithreading")]
pub use thread::Thread;
pub use thread::ThreadRef;

pub use api::*;

pub mod prelude {
    pub use crate::priority::{AnyPriority, Priority};
    #[cfg(feature = "multithreading")]
    pub use crate::{delay_until, thread::Thread};
}
