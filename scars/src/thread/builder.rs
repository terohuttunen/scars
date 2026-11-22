use super::IDLE_THREAD_ID;
use super::{RawThread, ThreadExecutionState, ThreadFn, ThreadRef};
use crate::kernel::hal::{Context, CoreId};
use crate::kernel::stack::StackRefMut;
use crate::local::{ConstLocalCell, LocalCell};
use crate::priority::Priority;
use crate::sync::atomic::{AtomicU32, Ordering};
use core::mem::MaybeUninit;
use scars_khal::ContextInfo;

static NEXT_FREE_THREAD_ID: AtomicU32 = AtomicU32::new(IDLE_THREAD_ID);

/// Configures a [`Thread`](super::Thread) between `init` and `attach`.
#[must_use = "a claimed thread runs nothing until `attach`"]
pub struct ThreadBuilder<const PRIO: Priority, F: ThreadFn> {
    thread: &'static mut RawThread,
    closure: &'static mut MaybeUninit<F>,
    stack: StackRefMut,
}

impl<const PRIO: Priority, F: ThreadFn> ThreadBuilder<PRIO, F> {
    pub(crate) fn new(
        thread: &'static mut RawThread,
        closure: &'static mut MaybeUninit<F>,
        stack: StackRefMut,
    ) -> Self {
        Self {
            thread,
            closure,
            stack,
        }
    }

    /// Initialize `cell` with `init` and link it into the thread's storage.
    /// Raises `RuntimeError::LocalStorageDuplicate` if the storage holds an
    /// entry of type `T`. `init` runs in the calling context and its value
    /// moves to the thread's.
    pub fn with_local<T: Send + 'static>(
        self,
        cell: &'static LocalCell<T>,
        init: impl FnOnce() -> T,
    ) -> Self {
        self.thread.local_storage.head().put_init_with(cell, init);
        self
    }

    /// Take `cell` and link it into the thread's storage. Raises
    /// `RuntimeError::LocalStorageDuplicate` if the storage holds an entry
    /// of type `T`.
    pub fn with_const_local<T: 'static>(self, cell: &'static ConstLocalCell<T>) -> Self {
        self.thread.local_storage.head().put_take(cell);
        self
    }

    /// Attach `closure` and set up the thread's context: `main_fn`, fixed
    /// at construction, runs with the closure's address as its argument
    /// on the stack given to `init`.
    pub fn attach(self, closure: F) -> ThreadHandle {
        let closure_ref = self.closure.write(closure);
        let closure_ptr = closure_ref as *const F as *const ();

        self.thread.stack.write(self.stack);
        let stack_ptr = unsafe { self.thread.stack.assume_init_ref() }.bottom_ptr();
        let stack_size = unsafe { self.thread.stack.assume_init_ref() }.alloc_size();

        self.thread.thread_id = NEXT_FREE_THREAD_ID.fetch_add(1, Ordering::SeqCst);

        unsafe {
            Context::init(
                self.thread.name,
                self.thread.main_fn,
                Some(closure_ptr as *const u8),
                stack_ptr,
                stack_size,
                self.thread.context.as_mut_ptr(),
            );
        }

        ThreadHandle {
            thread: self.thread,
        }
    }

    /// Attach `closure`, bind the thread to `core`, and place it
    /// directly in the `Running` state, returning its raw handle. For
    /// `core`'s idle thread: the initial execution context, set up
    /// before the scheduler exists, so it bypasses the scheduler
    /// start/resume path. The preempt lock (whose acquire reads the
    /// not-yet-installed scheduler) cannot be taken; the builder's
    /// `&'static mut` provides the exclusion for the writes.
    pub(crate) fn attach_running(self, core: CoreId, closure: F) -> &'static RawThread {
        self.thread.core = core;
        self.thread
            .set_state_exclusive(ThreadExecutionState::Running);
        self.attach(closure).raw()
    }

    /// Monitor the thread's CPU time per window against `budget`: `events`
    /// go to `sender` when a window reaches it. See
    /// [`time::execution_time`](crate::time::execution_time).
    #[cfg(feature = "execution-time-monitor")]
    pub fn monitor(
        self,
        budget: crate::time::Duration,
        sender: crate::events::sender::EventSender,
        events: crate::events::Events,
    ) -> Self {
        self.thread.monitor = Some(super::ExecutionTimeMonitor {
            budget,
            sender,
            events,
        });
        self
    }

    pub fn name(&self) -> &'static str {
        self.thread.name
    }

    pub fn base_priority(&self) -> Priority {
        self.thread.base_priority
    }

    pub fn stack_ref(&self) -> &StackRefMut {
        &self.stack
    }
}

/// `ThreadBuilder::with_local` does not link a value that is not `Send`.
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use core::marker::PhantomData;
/// use scars::Priority;
/// use scars::local::LocalCell;
/// use scars::thread::ThreadBuilder;
///
/// struct Token(PhantomData<*const ()>);
///
/// static TOKEN: LocalCell<Token> = LocalCell::new();
///
/// fn link(builder: ThreadBuilder<{ Priority::thread(1) }, fn() -> !>) {
///     let _ = builder.with_local(&TOKEN, || Token(PhantomData));
/// }
/// ```
#[cfg(doctest)]
struct WithLocalTakesSend;

/// Owner of an attached [`Thread`](super::Thread).
pub struct ThreadHandle {
    thread: &'static RawThread,
}

impl ThreadHandle {
    fn raw(&self) -> &'static RawThread {
        self.thread
    }

    /// Start the thread and return its reference.
    #[cfg(feature = "multithreading")]
    pub fn start(self) -> ThreadRef {
        // SAFETY: `attach` initialized the context and stack.
        unsafe { self.thread.start() };
        ThreadRef::new(self.thread)
    }

    pub fn name(&self) -> &'static str {
        self.raw().name
    }

    pub fn base_priority(&self) -> Priority {
        self.raw().base_priority
    }

    pub fn stack_ref(&self) -> &StackRefMut {
        unsafe { self.raw().stack.assume_init_ref() }
    }

    pub fn get_ref(&self) -> ThreadRef {
        unsafe { ThreadRef::from_ptr(self.raw() as *const _) }
    }
}
