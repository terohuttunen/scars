#![allow(unused_imports)]
pub(crate) mod clock;
#[cfg(any(feature = "execution-time", test))]
pub(crate) mod core_owned;
#[cfg(feature = "execution-time")]
pub(crate) mod execution_time;
pub(crate) mod idle;
pub(crate) mod scheduler;
pub(crate) mod stack;

use crate::cell::LockedCell;
use crate::println;
pub(crate) use crate::priority::{
    AnyPriority, AtomicPriority, InterruptPriority, Priority, ThreadPriority,
};
use crate::sync::lock::interrupt_lock::InterruptLockKey;
use core::cell::UnsafeCell;
use scars_khal::{ContextInfo, CoreController};
//pub use scheduler::print_threads;
pub(crate) use scheduler::Scheduler;
pub(crate) use stack::Stack;
pub mod abort;
pub mod atomic_queue;
pub(crate) mod hal;
pub mod list;
#[cfg(feature = "track-locks")]
pub(crate) mod lock_tracking;
pub mod syscall;
pub(crate) mod tracing;
#[cfg_attr(not(feature = "multithreading"), allow(dead_code))]
pub(crate) mod wait_queue;

/// Start the kernel on the calling core: install its scheduler and run
/// its idle thread. The khal reaches it through
/// `KernelCallbacks::start_kernel`.
///
/// # Safety
/// As `KernelCallbacks::start_kernel`.
#[unsafe(no_mangle)]
pub(crate) unsafe fn _start_kernel() -> ! {
    Scheduler::start_on(crate::kernel::hal::CoreId::current());
}
