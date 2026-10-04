mod builder;
mod raw_thread;
mod reference;

use crate::kernel::hal::CoreId;
#[cfg(any(feature = "raii-locks", feature = "priority-inheritance"))]
use crate::kernel::list::LinkedListTag;
use crate::kernel::{Priority, stack::StackRefMut};
pub use builder::*;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;

pub use raw_thread::*;
pub use reference::*;
use static_cell::ConstStaticCell;

pub const INVALID_THREAD_ID: u32 = 0;
pub const IDLE_THREAD_ID: u32 = 1;

#[cfg(feature = "raii-locks")]
pub struct LockListTag {}

#[cfg(feature = "raii-locks")]
impl LinkedListTag for LockListTag {}

#[cfg(feature = "priority-inheritance")]
pub struct InheritanceLockListTag {}

#[cfg(feature = "priority-inheritance")]
impl LinkedListTag for InheritanceLockListTag {}

pub struct ThreadInfo {
    pub name: &'static str,
    pub state: ThreadExecutionState,
    pub base_priority: Priority,
    pub core: CoreId,
    pub stack_addr: *const (),
    pub stack_size: usize,
    pub entry: *const (),
}

pub trait ThreadFn: FnMut() -> ! + Send + 'static {}

impl<F: FnMut() -> ! + Send + 'static> ThreadFn for F {}

pub struct Thread<const PRIO: Priority, F: ThreadFn, const CORE: CoreId = { CoreId::DEFAULT }> {
    thread: ConstStaticCell<RawThread>,
    closure: UnsafeCell<MaybeUninit<F>>,
}

impl<const PRIO: Priority, F: ThreadFn, const CORE: CoreId> Thread<PRIO, F, CORE> {
    /// Fails compilation where evaluated for a `PRIO` other than a
    /// thread priority.
    const PRIO_IS_THREAD: () = assert!(
        PRIO.is_thread(),
        "Thread priority must be a thread priority"
    );

    /// Fails compilation where evaluated for `Thread(0)`, the idle
    /// thread's priority.
    const PRIO_ABOVE_IDLE: () = assert!(
        !matches!(PRIO, Priority::Thread(0)),
        "Thread(0) is the idle thread's priority and never dispatched"
    );

    /// `PRIO` must be a thread priority above `Thread(0)`, which is the
    /// idle thread's: a thread the scheduler would never dispatch. Any
    /// other `PRIO` fails to compile.
    pub const fn new(name: &'static str) -> Thread<PRIO, F, CORE> {
        let () = Self::PRIO_ABOVE_IDLE;
        Self::new_unchecked(name)
    }

    /// A thread at any thread priority, the idle thread's `Thread(0)`
    /// included.
    pub(crate) const fn new_unchecked(name: &'static str) -> Thread<PRIO, F, CORE> {
        let () = Self::PRIO_IS_THREAD;
        Thread {
            thread: ConstStaticCell::new(RawThread::new(
                name,
                PRIO,
                CORE,
                Self::closure_wrapper as *const (),
            )),
            closure: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    unsafe extern "C" fn closure_wrapper(closure_ptr: *mut ::core::ffi::c_void) {
        let closure = unsafe { &mut *(closure_ptr as *mut F) };
        closure();
    }

    pub fn init(&'static self, stack: StackRefMut) -> ThreadBuilder<PRIO, F> {
        let thread = self.thread.take();
        unsafe {
            RawThread::init_at(thread as *mut _);
        }
        let closure = unsafe { &mut *self.closure.get() };
        ThreadBuilder::new(thread, closure, stack)
    }
}

/// `Thread::new` rejects an interrupt priority and `Thread(0)`.
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::Priority;
/// use scars::thread::Thread;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = Thread::<{ Priority::interrupt(1) }, fn() -> !>::new("thread");
/// }
/// ```
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::Priority;
/// use scars::thread::Thread;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = Thread::<{ Priority::thread(0) }, fn() -> !>::new("thread");
/// }
/// ```
#[cfg(doctest)]
struct NewRejectsPrio;

// SAFETY: `closure` is written by the builder's `attach` before the
// thread runs and read by the thread alone after.
unsafe impl<const PRIO: Priority, F: ThreadFn, const CORE: CoreId> Sync for Thread<PRIO, F, CORE> {}
