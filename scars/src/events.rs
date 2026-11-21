//! Events: the asynchronous communication primitive of SCARS.
//!
//! An event is a notification sent to a single recipient, either a thread
//! or an event handler. Sending neither blocks nor fails and is permitted
//! from any context, including an interrupt handler. A recipient retains
//! the events sent to it until it takes them: a thread takes them by
//! waiting, an event handler by running.
//!
//! Events are the only primitive that crosses cores. The locks underlying
//! the others are per-core and raise
//! [`RuntimeError::WrongCore`](crate::kernel::RuntimeError::WrongCore)
//! outside the core that owns them, restricting a channel, condvar or
//! mutex to threads on that core. A send to a recipient owned by another
//! core is routed to that core and delivered there.
//!
//! Events are identified by bit position. A single [`Events`] value
//! therefore denotes a set of events, as does a recipient's outstanding
//! set, which allows one wait to name several events and independent
//! senders to deliver without coordination.
//!
//! # Recipients
//!
//! Delivery differs by recipient kind:
//!
//! - A **thread** has the events added to its outstanding set, and is
//!   woken if they complete a set it is waiting for. It handles them at
//!   its own priority, on its own stack, and may block.
//! - An **event handler** ([`EventHandler`]) is a software interrupt.
//!   Delivery queues it on the core it is bound to, where it runs at its
//!   own interrupt priority through its own
//!   [`LocalStorage`](crate::local::LocalStorage), and may not block.
//!
//! # Senders
//!
//! [`EventSender`] is a `Copy` handle that delivers to the recipient which
//! produced it, with that recipient's type erased. Any `'static`, `Sync`
//! type implementing [`EventReceiver`] produces one through `sender()`. The
//! kernel implements the trait for threads and for event handlers; the
//! async executors forward to it.
//!
//! # Event handlers
//!
//! An [`EventHandler`] is declared with an interrupt priority up to
//! `MAX_INTERRUPT_PRIORITY`, asserted at construction. It has no
//! interrupt number: the service call of the core it is bound to runs it
//! once events are pending for it. Any context able to send events can
//! raise one.
//!
//! The service call runs the core's pending handlers one at a time, in
//! the order they were raised, with the core's interrupt threshold raised
//! to each handler's priority for its call. A handler preempts threads.
//! Hardware interrupt handlers above its priority preempt it; those at or
//! below it wait for its return. The service call runs at the lowest
//! hardware priority, so a handler starts once every running hardware
//! handler has returned, and an interrupt ceiling held by a thread delays
//! it. A handler does not preempt another event handler. A handler must
//! run to completion; waiting for events or otherwise blocking raises
//! [`RuntimeError::InterruptHandlerViolation`](crate::kernel::RuntimeError::InterruptHandlerViolation).
//!
//! # Waiting
//!
//! [`WaitEvents`] is the thread-side wait and requires the
//! `multithreading` feature. It holds the waited events together with the
//! [`EventOptions`] governing the wait, and is reusable: each call resets
//! the outcome of the previous one.
//!
//! | Call | Blocks | Result |
//! | --- | --- | --- |
//! | [`wait`](WaitEvents::wait) | until satisfied | the events taken |
//! | [`wait_until`](WaitEvents::wait_until) | until satisfied or the deadline | `Ok(taken)`, or [`WaitTimeoutError`] |
//! | [`try_wait`](WaitEvents::try_wait) | never | `Ok(taken)`, or [`TryWaitError`] |
//! | [`peek`](WaitEvents::peek) | never | the waited events currently outstanding |
//!
//! Waiting is permitted only from a thread. From an interrupt handler
//! these raise
//! [`RuntimeError::InterruptHandlerViolation`](crate::kernel::RuntimeError::InterruptHandlerViolation).
//! A wait able to suspend is further forbidden to the idle thread, and so
//! to code running in its context such as `init`.
//!
//! # What a wait takes
//!
//! A wait takes events from the outstanding set only on completion. The
//! wait mode determines completion: `wait_all`, the default, requires
//! every waited event; `wait_any` requires one. A wait that ends
//! otherwise, by timeout or unsatisfied without blocking, takes nothing. A
//! partly matched `wait_all` therefore retains what it accumulated, and a
//! subsequent wait on the same set can complete. [`TryWaitError`] and
//! [`WaitTimeoutError`] report the retained events.
//!
//! On completion a wait takes the events it named. `return_all` widens
//! this to the entire outstanding set but [`EXECUTOR_WAKEUP_EVENT`],
//! including events it did not name; the reserved event stays pending for
//! the executor or join that waits for it.
//!
//! # Reserved events
//!
//! [`EXECUTOR_WAKEUP_EVENT`] is reserved by the kernel to wake an async
//! executor, and must not be sent by applications.
//!
pub mod builder;
pub(crate) mod context;
pub mod handler;
pub mod options;
pub mod pending;
pub(crate) mod raw;
pub mod reference;
pub mod sender;

pub use builder::{EventHandlerBuilder, EventHandlerHandle};
pub use handler::{EventHandler, EventHandlerFn};
pub use options::EventOptions;
pub use reference::EventHandlerRef;
pub use sender::{EventReceiver, EventSender};

#[cfg(feature = "multithreading")]
use options::{EventOptionsBuilder, WaitAnyMode, event_options_state};

use crate::sync::atomic::AtomicU32;
// Imports used only by the thread-wait path (`WaitEvents`).
#[cfg(feature = "multithreading")]
use {
    crate::kernel::scheduler::{ExecutionContext, Scheduler},
    crate::sync::atomic::{AtomicU8, Ordering},
    crate::syscall,
    crate::thread::RawThread,
    crate::time::Instant,
    core::pin::Pin,
};

/// Type alias for event mask values, making it easy to change the underlying type
pub type Events = u32;

/// Type alias for atomic event mask values
pub type AtomicEvents = AtomicU32;

/// Event reserved by the kernel to wake an async executor.
///
/// The highest event, so applications have the whole range below it.
pub const EXECUTOR_WAKEUP_EVENT: Events = 1 << (Events::BITS - 1);

/// Error returned by try_wait when events are not immediately available
#[cfg(feature = "multithreading")]
#[derive(Copy, Clone, Debug)]
pub enum TryWaitError {
    /// Would block waiting for events. Contains the events that are currently pending.
    WouldBlock(Events),
}

/// Error returned by wait_until when timeout is reached
#[cfg(feature = "multithreading")]
#[derive(Copy, Clone, Debug)]
pub enum WaitTimeoutError {
    /// The deadline passed before the wait was satisfied. Contains the
    /// waited events that had arrived by then; they remain pending, so a
    /// later wait on the same set can still complete.
    Timeout(Events),
}

/// How a wait ended.
///
/// Reset to [`WaitOutcome::Completed`] before each wait; the kernel
/// overwrites it on the paths that end a wait for a reason the caller
/// has to tell apart from ordinary completion.
#[cfg(feature = "multithreading")]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum WaitOutcome {
    /// The wait was satisfied by the events it waited for.
    Completed = 0,
    /// The deadline passed before the wait was satisfied.
    TimedOut = 1,
    /// The wait was not satisfied and was not permitted to suspend.
    WouldBlock = 2,
}

/// [`WaitOutcome`] in an atomic cell: the kernel writes it from the
/// timer wake path while the waiter reads it after resuming.
#[cfg(feature = "multithreading")]
#[derive(Debug)]
#[repr(transparent)]
struct AtomicWaitOutcome(AtomicU8);

#[cfg(feature = "multithreading")]
impl AtomicWaitOutcome {
    const fn new(outcome: WaitOutcome) -> Self {
        Self(AtomicU8::new(outcome as u8))
    }

    fn load(&self, ordering: Ordering) -> WaitOutcome {
        match self.0.load(ordering) {
            0 => WaitOutcome::Completed,
            1 => WaitOutcome::TimedOut,
            _ => WaitOutcome::WouldBlock,
        }
    }

    fn store(&self, outcome: WaitOutcome, ordering: Ordering) {
        self.0.store(outcome as u8, ordering)
    }
}

/// Event synchronization primitive for thread communication.
///
/// WaitEvents provides a mechanism for threads to wait for specific events
/// and receive events from other threads.
///
/// # Memory Ordering
///
/// WaitEvents uses optimized atomic operations:
/// - Regular accessors use Acquire/Release ordering for performance
/// - Critical synchronization points use SeqCst for correctness
/// - All operations are thread-safe and lock-free
///
/// # Examples
///
/// Basic event waiting:
/// ```rust,ignore
/// // Create WaitEvents waiting for events 1 and 4
/// let mut context = WaitEvents::with_events(0b10010);
/// let received = context.wait(); // Blocks until both events 1 and 4 are received
/// ```
///
/// Using builder pattern:
/// ```rust,ignore
/// let mut context = WaitEvents::builder()
///     .events(0b1111)
///     .wait_any()        // Wait for ANY event (not all)
///     .build();
/// ```
///
/// Non-blocking check:
/// ```rust,ignore
/// let mut context = WaitEvents::builder()
///     .events(0b0001)
///     .wait_any()
///     .no_wait()
///     .build();
///
/// match context.try_wait() {
///     Ok(events) => println!("Event received: {}", events),
///     Err(TryWaitError::WouldBlock(pending)) => {
///         println!("Would block - pending: {:x}", pending);
///     }
/// }
/// ```
///
/// Wait with timeout:
/// ```rust,ignore
/// use scars::time::{Instant, Duration};
///
/// let mut context = WaitEvents::with_events(0b1010);
/// let deadline = Instant::now() + Duration::from_millis(100);
///
/// match context.wait_until(deadline) {
///     Ok(()) => println!("Events received in time!"),
///     Err(WaitTimeoutError::Timeout(received)) => {
///         println!("Timeout - received: {:x}", received);
///     }
/// }
/// ```
#[cfg(feature = "multithreading")]
#[derive(Debug)]
pub struct WaitEvents {
    // Configuration (set by user)
    waited_events: AtomicEvents,
    options: EventOptions,

    // Results (set by kernel)
    returned_events: AtomicEvents,
    outcome: AtomicWaitOutcome,
}

#[cfg(feature = "multithreading")]
impl WaitEvents {
    pub const fn new() -> Self {
        Self {
            waited_events: AtomicEvents::new(0),
            options: EventOptions::empty(), // Default: wait for ALL, blocking, clear unwanted
            returned_events: AtomicEvents::new(0),
            outcome: AtomicWaitOutcome::new(WaitOutcome::Completed),
        }
    }

    pub fn with_events(events: Events) -> Self {
        let context = Self::new();
        context.set_events(events);
        context
    }

    /// Create WaitEvents with specified events and options
    pub fn with_options(events: Events, options: EventOptions) -> Self {
        Self {
            waited_events: AtomicEvents::new(events),
            options,
            returned_events: AtomicEvents::new(0),
            outcome: AtomicWaitOutcome::new(WaitOutcome::Completed),
        }
    }

    /// Create a builder for constructing WaitEvents with fluent API
    pub fn builder() -> WaitEventsBuilder {
        WaitEventsBuilder::new()
    }

    pub fn set_events(&self, events: Events) {
        self.waited_events.store(events, Ordering::Release);
    }

    pub fn events(&self) -> Events {
        self.waited_events.load(Ordering::Acquire)
    }

    /// How the last wait ended.
    pub(crate) fn outcome(&self) -> WaitOutcome {
        self.outcome.load(Ordering::SeqCst)
    }

    /// Record how a wait ended. Called by the kernel to report an
    /// outcome other than [`WaitOutcome::Completed`], and by each wait
    /// entry point to reset before it starts.
    pub(crate) fn set_outcome(&self, outcome: WaitOutcome) {
        self.outcome.store(outcome, Ordering::SeqCst);
    }

    /// Get current event options
    pub fn options(&self) -> EventOptions {
        self.options
    }

    /// Set event options (not thread-safe, should be called before waiting)
    pub fn set_options(&mut self, options: EventOptions) {
        self.options = options;
    }

    /// Check if waiting for ANY events (true) or ALL events (false)
    pub fn wait_any(&self) -> bool {
        self.options.wait_any_enabled()
    }

    /// Check if this is a non-blocking wait
    pub fn no_wait(&self) -> bool {
        self.options.no_wait_enabled()
    }

    /// Check if every pending event but `EXECUTOR_WAKEUP_EVENT` is
    /// returned and cleared
    pub fn return_all(&self) -> bool {
        self.options.return_all_enabled()
    }

    /// Get and clear the events that were determined by kernel to be returned
    pub(crate) fn take_returned_events(&self) -> Events {
        self.returned_events.swap(0, Ordering::SeqCst)
    }

    /// Mask of a thread's pending events this wait takes when it completes.
    ///
    /// `return_all` takes everything pending but `EXECUTOR_WAKEUP_EVENT`;
    /// otherwise only the waited events.
    fn consume_mask(&self) -> Events {
        if self.options.return_all_enabled() {
            !EXECUTOR_WAKEUP_EVENT
        } else {
            self.events()
        }
    }

    /// Take this wait's events out of `thread`'s pending set and record them
    /// as the events the wait returns.
    pub(crate) fn consume_pending_events(&self, thread: Pin<&RawThread>) -> Events {
        let mask = self.consume_mask();
        let received = thread.pending_events.fetch_and(!mask, Ordering::SeqCst) & mask;
        self.returned_events.store(received, Ordering::SeqCst);
        received
    }

    /// Determine if a thread should be resumed based on pending events and wait criteria
    ///
    /// This is used by `send_events()` to decide whether to resume a waiting thread.
    ///
    /// # Arguments
    ///
    /// * `all_pending` - All pending events for the thread (including the newly sent ones)
    ///
    /// # Returns
    ///
    /// Returns `true` if the thread should be resumed, `false` otherwise.
    pub(crate) fn should_resume(&self, all_pending: Events) -> bool {
        let waited_events = self.events();
        let matched = all_pending & waited_events;

        if self.wait_any() {
            matched != 0 // Resume if any requested event is available
        } else {
            matched == waited_events // Resume if all requested events are available
        }
    }

    // Wait operations that make syscalls

    /// Wait for events indefinitely.
    ///
    /// Blocks the current thread until the specified events are received.
    /// The behavior depends on the EventOptions:
    /// - `wait_all()` (default): Waits for ALL specified events
    /// - `wait_any()`: Waits for ANY of the specified events
    ///
    /// The returned events depend on the clearing options:
    /// - **Default**: Returns only the requested events that were received
    /// - **`return_all()`**: Returns every pending event but
    ///   `EXECUTOR_WAKEUP_EVENT` (may include unrequested events)
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// let mut context = WaitEvents::with_events(0b1010); // Wait for events 1 and 3
    /// let received = context.wait(); // Blocks until both events 1 and 3 are received
    /// println!("Received: {:b}", received);
    /// ```
    ///
    /// ```rust,ignore
    /// let mut context = WaitEvents::builder()
    ///     .events(0b1010)
    ///     .wait_any()
    ///     .build();
    /// let received = context.wait(); // Blocks until either event 1 OR event 3 is received
    /// ```
    pub fn wait(&mut self) -> Events {
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(current_thread) => {
                // Clear the outcome of any previous wait on this context.
                self.set_outcome(WaitOutcome::Completed);

                // SAFETY: `self` is borrowed exclusively for the call.
                unsafe { syscall::thread_wait_event(self as *mut _) };

                // After syscall returns, check for any additional events that may have been sent
                // while the thread was blocked/unblocked and return the received events
                let (consumed, _available) = self.finalize_wait(current_thread);
                consumed
            }
            ExecutionContext::Interrupt(_) => {
                // Error: cannot wait in an interrupt handler
                crate::runtime_error!(crate::kernel::RuntimeError::InterruptHandlerViolation);
            }
        }
    }

    /// Wait for events with a timeout deadline.
    ///
    /// Blocks the current thread until either:
    /// - The specified events are received (returns `Ok(Events)`)
    /// - The deadline is reached (returns `Err(WaitTimeoutError::Timeout(received))`)
    ///
    /// Events that arrive after the deadline and before the call returns
    /// complete the wait.
    ///
    /// The wait behavior depends on EventOptions like `wait()`, and the returned/error
    /// events follow the same clearing rules as documented in the error types.
    ///
    /// # Arguments
    ///
    /// * `deadline` - Absolute time when the wait should timeout
    ///
    /// # Returns
    ///
    /// * `Ok(Events)` - Events were received before the deadline. The returned events depend on EventOptions:
    ///   - **Default**: Only the requested events that were received
    ///   - **`return_all()`**: Every pending event but `EXECUTOR_WAKEUP_EVENT` that was received (may include unrequested events)
    /// * `Err(WaitTimeoutError::Timeout(received))` - Deadline was reached. Contains events received before timeout.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use scars::time::{Instant, Duration};
    ///
    /// let mut context = WaitEvents::with_events(0b0001);
    /// let deadline = Instant::now() + Duration::from_millis(100);
    ///
    /// match context.wait_until(deadline) {
    ///     Ok(events) => {
    ///         println!("Event received: {:b}", events);
    ///     }
    ///     Err(WaitTimeoutError::Timeout) => {
    ///         println!("Timed out waiting for events");
    ///     }
    /// }
    /// ```
    ///
    /// Timeout with partial event reception:
    /// ```rust,ignore
    /// let mut context = WaitEvents::with_events(0b1111); // Wait for events 0,1,2,3
    /// let deadline = Instant::now() + Duration::from_millis(50);
    ///
    /// // Assume only events 0 and 1 arrive before timeout
    /// match context.wait_until(deadline) {
    ///     Ok(events) => {
    ///         println!("All events received: {:b}", events);
    ///     }
    ///     Err(WaitTimeoutError::Timeout(received)) => {
    ///         println!("Timed out - received: {:b}", received);
    ///         // received = events that were received before timeout
    ///     }
    /// }
    /// ```
    ///
    /// Success with `return_all()` option:
    /// ```rust,ignore
    /// let mut context = WaitEvents::builder()
    ///     .events(0b0011) // Wait for events 0,1
    ///     .return_all()
    ///     .build();
    ///
    /// // Assume events 0,1,4 arrive before timeout
    /// match context.wait_until(deadline) {
    ///     Ok(events) => {
    ///         // events = 0b10011 (includes unrequested event 4 due to return_all)
    ///         println!("Got extra events: {:b}", events);
    ///     }
    ///     _ => {}
    /// }
    /// ```
    ///
    /// Timeout with `return_all()` option:
    /// ```rust,ignore
    /// let mut context = WaitEvents::builder()
    ///     .events(0b0011) // Wait for events 0,1
    ///     .return_all()
    ///     .build();
    ///
    /// // Assume only event 4 arrives before timeout (not what we're waiting for)
    /// match context.wait_until(deadline) {
    ///     Err(WaitTimeoutError::Timeout(received)) => {
    ///         // received shows what events were received before timeout
    ///         println!("Error - received: {:b}", received);
    ///     }
    ///     _ => {}
    /// }
    /// ```
    pub fn wait_until(&mut self, deadline: Instant) -> Result<Events, WaitTimeoutError> {
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(current_thread) => {
                // Clear the outcome of any previous wait on this context.
                self.set_outcome(WaitOutcome::Completed);

                // SAFETY: `self` is borrowed exclusively for the call.
                unsafe { syscall::thread_wait_event_until(self as *mut _, deadline) };

                // After syscall returns, check for any additional events that may have been sent
                // while the thread was blocked/unblocked
                let (consumed, available) = self.finalize_wait(current_thread);

                // Anything but completion means the wait was not satisfied
                // when it returned. Nothing was taken, so report what had
                // arrived: the caller sees the progress and the events stay
                // pending for a later attempt.
                if self.outcome() == WaitOutcome::Completed {
                    Ok(consumed)
                } else {
                    Err(WaitTimeoutError::Timeout(available & self.events()))
                }
            }
            ExecutionContext::Interrupt(_) => {
                // Error: cannot wait in an interrupt handler
                crate::runtime_error!(crate::kernel::RuntimeError::InterruptHandlerViolation);
            }
        }
    }

    fn finalize_wait(&self, thread: Pin<&RawThread>) -> (Events, Events) {
        // Clear the current_wait_events pointer now that thread is returning from syscall
        // Keep SeqCst here for thread coordination.
        //
        // A non-null pointer means the wait suspended, and the wake paths only
        // make the thread ready, so its events are still pending. Take them
        // here. A wait that did not suspend consumed in the syscall.
        let suspended = !thread
            .current_wait_events
            .swap(core::ptr::null_mut(), Ordering::SeqCst)
            .is_null();
        if suspended {
            // A suspended wait is satisfied when the events it waited for
            // are pending at this point, whichever path woke it: an
            // event that lands after the timer wake and before this read
            // still completes the wait. A satisfied wait takes its
            // events; an unsatisfied one leaves what it collected
            // pending, so a later wait can complete on it. The
            // non-suspending paths follow the same rule.
            let pending = thread.pending_events.load(Ordering::SeqCst);
            if self.should_resume(pending) {
                self.consume_pending_events(thread);
                self.set_outcome(WaitOutcome::Completed);
            }
        }

        // Get the events that the kernel determined should be returned to the user
        let returned = self.take_returned_events();

        // Peek at current pending events for the available field
        // (These might include events that arrived after kernel's decision)
        let available = thread.pending_events.load(Ordering::SeqCst);

        // Return what kernel said we consumed, plus current available state
        (returned, available)
    }

    /// Try to wait for events without blocking.
    ///
    /// Checks if the specified events are immediately available without blocking
    /// the thread. This is useful for polling-style event checking.
    ///
    /// The returned/error events depend on EventOptions as documented in the error types.
    ///
    /// # Returns
    ///
    /// * `Ok(Events)` - Events were immediately available. The returned events depend on EventOptions:
    ///   - **Default**: Only the requested events that were available
    ///   - **`return_all()`**: Every pending event but `EXECUTOR_WAKEUP_EVENT` that was available (may include unrequested events)
    /// * `Err(TryWaitError::WouldBlock(pending))` - Events are not available. Contains currently pending events.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// let mut context = WaitEvents::with_events(0b0001);
    ///
    /// match context.try_wait() {
    ///     Ok(events) => {
    ///         println!("Event immediately available: {:b}", events);
    ///     }
    ///     Err(TryWaitError::WouldBlock(pending)) => {
    ///         println!("Would block - pending: {:b}", pending);
    ///         // pending shows all currently pending events
    ///     }
    /// }
    /// ```
    ///
    /// Success with `return_all()` option:
    /// ```rust,ignore
    /// let mut context = WaitEvents::builder()
    ///     .events(0b0011) // Wait for events 0,1
    ///     .return_all()
    ///     .build();
    ///
    /// // Assume events 0,1,4 are immediately available
    /// match context.try_wait() {
    ///     Ok(events) => {
    ///         // events = 0b10011 (includes unrequested event 4 due to return_all)
    ///         println!("Got extra events: {:b}", events);
    ///     }
    ///     _ => {}
    /// }
    /// ```
    ///
    /// Would block with `return_all()` option:
    /// ```rust,ignore
    /// let mut context = WaitEvents::builder()
    ///     .events(0b0011) // Wait for events 0,1
    ///     .return_all()
    ///     .build();
    ///
    /// // Assume only event 4 is pending (not what we're waiting for)
    /// match context.try_wait() {
    ///     Err(TryWaitError::WouldBlock(pending)) => {
    ///         // pending shows all currently pending events
    ///         println!("Error - pending: {:b}", pending);
    ///     }
    ///     _ => {}
    /// }
    /// ```
    ///
    /// Polling loop example:
    /// ```rust,ignore
    /// let mut context = WaitEvents::with_events(0b1111);
    ///
    /// loop {
    ///     match context.try_wait() {
    ///         Ok(events) => {
    ///             println!("Got events: {:b}", events);
    ///             break;
    ///         }
    ///         Err(TryWaitError::WouldBlock(_)) => {
    ///             // Do other work while waiting
    ///             // Could also check if available events contains useful data
    ///             do_other_work();
    ///         }
    ///     }
    /// }
    /// ```
    pub fn try_wait(&mut self) -> Result<Events, TryWaitError> {
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(current_thread) => {
                // Clear the outcome of any previous wait on this context.
                self.set_outcome(WaitOutcome::Completed);

                // The kernel tests the wait and returns either way; it
                // never suspends on this syscall.
                // SAFETY: `self` is borrowed exclusively for the call.
                unsafe { syscall::thread_try_wait_event(self as *mut _) };

                // Check if we got events or would block
                let (consumed, available) = self.finalize_wait(current_thread);

                if self.outcome() == WaitOutcome::Completed {
                    // Got events - return what was consumed
                    Ok(consumed)
                } else {
                    // Would block - return what was available
                    Err(TryWaitError::WouldBlock(available))
                }
            }
            ExecutionContext::Interrupt(_) => {
                // Error: cannot wait in an interrupt handler
                crate::runtime_error!(crate::kernel::RuntimeError::InterruptHandlerViolation);
            }
        }
    }

    /// Peek at pending events without consuming them.
    ///
    /// This method returns all currently pending events for the current thread
    /// that match the waited events, without clearing any events. This is
    /// useful for checking event availability before deciding how to proceed.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// let context = WaitEvents::with_events(0b0101);
    ///
    /// // Check what events are pending without consuming them
    /// let pending = context.peek();
    /// if pending & HIGH_PRIORITY_EVENT != 0 {
    ///     // Handle high priority events immediately
    ///     let events = context.wait();
    /// } else if pending != 0 {
    ///     // Some events are available, but maybe defer processing
    ///     do_other_work();
    /// } else {
    ///     // No events pending, safe to block
    ///     let events = context.wait();
    /// }
    /// ```
    pub fn peek(&self) -> Events {
        match Scheduler::current_execution_context() {
            ExecutionContext::Thread(current_thread) => {
                let events = self.events();
                let all_pending = current_thread.peek_pending_events();

                // Return only the events we're waiting for that are currently pending
                all_pending & events
            }
            ExecutionContext::Interrupt(_) => {
                // Error: there is no waiting thread whose events to peek at
                crate::runtime_error!(crate::kernel::RuntimeError::InterruptHandlerViolation);
            }
        }
    }
}

/// Builder for constructing [`WaitEvents`].
///
/// Mirrors [`EventOptionsBuilder`] one transition for one: the wait mode
/// mutually exclusive, and `no_wait` is reachable only from a `wait_any`
/// mode. A sequence that yields valid [`EventOptions`] yields a valid
/// `WaitEvents`; nothing else compiles.
///
/// # Examples
///
/// ```rust,ignore
/// let context = WaitEvents::builder()
///     .events(0x05)
///     .wait_any()
///     .build();
///
/// let context = WaitEvents::builder().events(0x03).return_all().build();
///
/// // None of these compile:
/// // WaitEvents::builder().wait_all().no_wait();        // no_wait needs wait_any
/// // WaitEvents::builder().no_wait().wait_all();        // the mode is already set
/// ```
#[cfg(feature = "multithreading")]
pub struct WaitEventsBuilder<
    WaitMode = event_options_state::Unset,
    ClearMode = event_options_state::Unset,
    BlockMode = event_options_state::Unset,
> {
    events: Events,
    options: EventOptionsBuilder<WaitMode, ClearMode, BlockMode>,
}

#[cfg(feature = "multithreading")]
impl<W, C, B> WaitEventsBuilder<W, C, B> {
    /// Set the events to wait for
    pub const fn events(mut self, events: Events) -> Self {
        self.events = events;
        self
    }

    /// Build the WaitEvents
    pub const fn build(self) -> WaitEvents {
        WaitEvents {
            waited_events: AtomicEvents::new(self.events),
            options: self.options.build(),
            returned_events: AtomicEvents::new(0),
            outcome: AtomicWaitOutcome::new(WaitOutcome::Completed),
        }
    }
}

#[cfg(feature = "multithreading")]
impl WaitEventsBuilder {
    const fn new() -> Self {
        Self {
            events: 0,
            options: EventOptions::builder(),
        }
    }

    /// Wait for ANY of the specified events
    pub const fn wait_any(self) -> WaitEventsBuilder<event_options_state::WaitAny> {
        WaitEventsBuilder {
            events: self.events,
            options: self.options.wait_any(),
        }
    }

    /// Wait for ALL of the specified events (default)
    pub const fn wait_all(self) -> WaitEventsBuilder<event_options_state::WaitAll> {
        WaitEventsBuilder {
            events: self.events,
            options: self.options.wait_all(),
        }
    }

    /// Return and clear every pending event but `EXECUTOR_WAKEUP_EVENT`
    /// (forces wait_any mode)
    pub const fn return_all(
        self,
    ) -> WaitEventsBuilder<event_options_state::WaitAny, event_options_state::ReturnAll> {
        WaitEventsBuilder {
            events: self.events,
            options: self.options.return_all(),
        }
    }
}

#[cfg(feature = "multithreading")]
impl WaitEventsBuilder<event_options_state::WaitAny> {
    /// Return and clear every pending event but `EXECUTOR_WAKEUP_EVENT`
    pub const fn return_all(
        self,
    ) -> WaitEventsBuilder<event_options_state::WaitAny, event_options_state::ReturnAll> {
        WaitEventsBuilder {
            events: self.events,
            options: self.options.return_all(),
        }
    }

    /// Non-blocking check for events
    pub const fn no_wait(
        self,
    ) -> WaitEventsBuilder<
        event_options_state::WaitAny,
        event_options_state::Unset,
        event_options_state::NoWait,
    > {
        WaitEventsBuilder {
            events: self.events,
            options: self.options.no_wait(),
        }
    }
}

#[cfg(feature = "multithreading")]
impl<W> WaitEventsBuilder<W, event_options_state::ReturnAll, event_options_state::Unset> {
    /// Non-blocking check (only available with WaitAny mode)
    pub const fn no_wait(
        self,
    ) -> WaitEventsBuilder<W, event_options_state::ReturnAll, event_options_state::NoWait>
    where
        W: WaitAnyMode,
    {
        WaitEventsBuilder {
            events: self.events,
            options: self.options.no_wait(),
        }
    }
}

// These tests construct `WaitEvents`, which only exists with `multithreading`.
#[cfg(all(test, feature = "multithreading"))]
mod tests {
    use super::*;

    #[test_case]
    fn test_event_options_constructors() {
        // Test default
        let default_opts = EventOptions::default();
        assert!(!default_opts.wait_any_enabled());
        assert!(!default_opts.no_wait_enabled());
        assert!(!default_opts.return_all_enabled());

        // Test wait_any
        let wait_any_opts = EventOptions::wait_any();
        assert!(wait_any_opts.wait_any_enabled());
        assert!(!wait_any_opts.no_wait_enabled());
        assert!(!wait_any_opts.return_all_enabled());

        // Test wait_all
        let wait_all_opts = EventOptions::wait_all();
        assert!(!wait_all_opts.wait_any_enabled());
        assert!(!wait_all_opts.no_wait_enabled());
        assert!(!wait_all_opts.return_all_enabled());

        // Test no_wait
        let no_wait_opts = EventOptions::no_wait();
        assert!(no_wait_opts.wait_any_enabled());
        assert!(no_wait_opts.no_wait_enabled());
        assert!(!no_wait_opts.return_all_enabled());

        // Test return_all
        let return_all_opts = EventOptions::return_all();
        assert!(return_all_opts.wait_any_enabled());
        assert!(!return_all_opts.no_wait_enabled());
        assert!(return_all_opts.return_all_enabled());
    }

    #[test_case]
    fn test_context_construction() {
        // Test new()
        let context = WaitEvents::new();
        assert_eq!(context.events(), 0);
        assert!(!context.wait_any());
        assert!(!context.no_wait());
        assert!(!context.return_all());

        // Test with_events()
        let context = WaitEvents::with_events(0x0F);
        assert_eq!(context.events(), 0x0F);
        assert!(!context.wait_any());

        // Test with_options()
        let opts = EventOptions::wait_any();
        let context = WaitEvents::with_options(0x05, opts);
        assert_eq!(context.events(), 0x05);
        assert!(context.wait_any());
        assert!(!context.no_wait());
        assert!(!context.return_all());
    }

    #[test_case]
    fn test_context_basic_operations() {
        let context = WaitEvents::new();

        // Test set_events
        context.set_events(0x12);
        assert_eq!(context.events(), 0x12);
    }

    #[test_case]
    fn test_context_options_accessors() {
        let mut context = WaitEvents::new();

        // Initial state
        assert!(!context.wait_any());
        assert!(!context.no_wait());
        assert!(!context.return_all());

        // Test set_options
        let opts = EventOptions::wait_any();
        context.set_options(opts);
        assert!(context.wait_any());
        assert!(!context.no_wait());
        assert!(!context.return_all());

        // Test options() getter
        let retrieved_opts = context.options();
        assert!(retrieved_opts.wait_any_enabled());
        assert!(!retrieved_opts.no_wait_enabled());
        assert!(!retrieved_opts.return_all_enabled());
    }

    #[test_case]
    fn test_event_options_combinations() {
        // Test valid combinations
        let opts1 = EventOptions::wait_all();
        assert!(!opts1.wait_any_enabled());

        let opts2 = EventOptions::no_wait(); // Implies wait_any
        assert!(opts2.wait_any_enabled());
        assert!(opts2.no_wait_enabled());

        let opts3 = EventOptions::return_all(); // Implies wait_any
        assert!(opts3.wait_any_enabled());
        assert!(opts3.return_all_enabled());

        // Test that EventOptions is Copy and Clone
        let opts4 = opts1;
        assert_eq!(opts4.wait_any_enabled(), opts1.wait_any_enabled());

        let opts5 = opts1.clone();
        assert_eq!(opts5.wait_any_enabled(), opts1.wait_any_enabled());

        // Test bitwise operations
        let opts6 = EventOptions::WAIT_ANY | EventOptions::RETURN_ALL;
        assert!(opts6.wait_any_enabled());
        assert!(!opts6.no_wait_enabled());
    }

    #[test_case]
    fn test_context_edge_cases() {
        // Test with maximum event values
        let context = WaitEvents::with_events(0xFFFFFFFF);
        assert_eq!(context.events(), 0xFFFFFFFF);

        // Test with zero events
        let context = WaitEvents::with_events(0);
        assert_eq!(context.events(), 0);
    }

    #[test_case]
    fn test_event_options_debug_and_clone() {
        let opts = EventOptions::wait_any();

        // Test Clone trait
        let cloned_opts = opts.clone();
        assert_eq!(cloned_opts.wait_any_enabled(), opts.wait_any_enabled());
        assert_eq!(cloned_opts.no_wait_enabled(), opts.no_wait_enabled());
        assert_eq!(cloned_opts.return_all_enabled(), opts.return_all_enabled());

        // Test Copy trait (implicit via assignment)
        let copied_opts = opts;
        assert_eq!(copied_opts.wait_any_enabled(), opts.wait_any_enabled());

        // Test bitflags operations
        assert!(opts.contains(EventOptions::WAIT_ANY));
        assert!(!opts.contains(EventOptions::NO_WAIT));
        assert!(opts.intersects(EventOptions::WAIT_ANY | EventOptions::NO_WAIT));
    }

    #[test_case]
    fn test_builder_pattern() {
        // Test basic builder usage
        let context = WaitEvents::builder().events(0x0F).wait_any().build();

        assert_eq!(context.events(), 0x0F);
        assert!(context.wait_any());
        assert!(!context.no_wait());
        assert!(!context.return_all());

        let context = WaitEvents::builder().events(0x05).wait_all().build();

        assert_eq!(context.events(), 0x05);
        assert!(!context.wait_any());
        assert!(!context.return_all());

        // Test return_all path
        let context = WaitEvents::builder().events(0x03).return_all().build();

        assert_eq!(context.events(), 0x03);
        assert!(context.wait_any()); // return_all implies wait_any
        assert!(context.return_all());

        // Test no_wait
        let context = WaitEvents::builder()
            .events(0x01)
            .wait_any()
            .no_wait()
            .build();

        assert_eq!(context.events(), 0x01);
        assert!(context.wait_any()); // no_wait implies wait_any
        assert!(context.no_wait());
    }

    #[test_case]
    fn test_builder_typestate_validation() {
        // These should compile - valid combinations
        let _valid1 = WaitEvents::builder().events(0x01).wait_all().build();
        let _valid2 = WaitEvents::builder().events(0x01).return_all().build();
        let _valid3 = WaitEvents::builder().events(0x01).wait_any().build();

        // Test that we can chain other methods after typestate transitions
        let _valid4 = WaitEvents::builder().events(0x02).wait_any().build();

        // The following would NOT compile due to typestate constraints:
        // WaitEvents::builder().wait_all().return_all();  // return_all needs wait_any
        // WaitEvents::builder().wait_all().no_wait();     // no_wait needs wait_any
        // WaitEvents::builder().no_wait().wait_all();     // the mode is already set
    }

    /// The builder delegates to `EventOptionsBuilder`, so every sequence
    /// must produce the options that the same sequence produces there.
    /// Hand-rolled flag math that drifts from it is what let a `no_wait`
    /// wait keep `wait_all` semantics.
    #[test_case]
    fn test_builder_agrees_with_event_options_builder() {
        macro_rules! agree {
            ($($chain:ident).+) => {
                assert_eq!(
                    WaitEvents::builder().events(0x1).$($chain()).+.build().options(),
                    EventOptions::builder().$($chain()).+.build()
                );
            };
        }

        agree!(wait_any);
        agree!(wait_all);
        agree!(return_all);
        agree!(wait_any.no_wait);
        agree!(wait_any.return_all);
        agree!(return_all.no_wait);
        agree!(wait_any.return_all.no_wait);
    }

    #[test_case]
    fn test_peek_functionality() {
        let context = WaitEvents::with_events(0x0F);

        // Initially no events pending, peek should return 0
        assert_eq!(context.peek(), 0);

        // Test that peek returns only the events we're waiting for
        // Note: In actual usage, events would be sent by other threads
        // For this test, we'll simulate the scenario by verifying the filtering logic
        assert_eq!(context.events(), 0x0F);

        // Test that peek is non-consuming - we can call it multiple times
        assert_eq!(context.peek(), 0);
        assert_eq!(context.peek(), 0);
    }

    #[test_case]
    fn test_consume_mask() {
        // Default: only the waited events are taken, the rest stay pending
        let context = WaitEvents::with_events(0b1010); // Wait for events 1 and 3
        assert_eq!(context.consume_mask(), 0b1010);

        // return_all: everything pending but the executor wakeup is taken
        let context = WaitEvents::with_options(0b0011, EventOptions::return_all());
        assert_eq!(context.consume_mask(), !EXECUTOR_WAKEUP_EVENT);

        let context = WaitEvents::with_options(0b0101, EventOptions::wait_any());
        assert_eq!(context.consume_mask(), 0b0101);
    }

    #[test_case]
    fn test_take_returned_events_leaves_zero() {
        // Every wait ends by taking this, which leaves it zero for the next one
        let context = WaitEvents::with_events(0b1010);
        context.returned_events.store(0b1010, Ordering::SeqCst);

        assert_eq!(context.take_returned_events(), 0b1010);
        assert_eq!(context.take_returned_events(), 0);
    }

    /// Unit tests run in idle context. A wait configured `no_wait` never
    /// suspends, so it must not trip the scheduler's idle-thread guard —
    /// with or without its events pending. A blocking wait stays
    /// forbidden there even when its events happen to be available,
    /// which no test can cover: the guard aborts the test binary.
    #[test_case]
    fn test_no_wait_from_idle_does_not_block() {
        // Bits outside the range the other tests inspect, so a failure
        // here cannot leave state that perturbs them.
        const PRESENT: Events = 1 << 16;
        const ABSENT: Events = 1 << 17;

        // Nothing pending: returns empty-handed instead of suspending.
        let mut context = WaitEvents::builder()
            .events(ABSENT)
            .wait_any()
            .no_wait()
            .build();
        assert_eq!(context.wait(), 0);

        // Pending: returns the events and takes them out of the set.
        unsafe { crate::thread::ThreadRef::current() }.send_events(PRESENT);
        let mut context = WaitEvents::builder()
            .events(PRESENT)
            .wait_any()
            .no_wait()
            .build();
        assert_eq!(context.wait(), PRESENT);
        assert_eq!(context.peek(), 0);
    }

    /// `return_all` widens what a *completed* wait takes to everything
    /// pending. An unsatisfied one must still take nothing, or it sweeps
    /// up events it was never waiting for.
    #[test_case]
    fn test_unsatisfied_return_all_takes_nothing() {
        const WAITED: Events = 1 << 26;
        const OTHER: Events = 1 << 27;

        unsafe { crate::thread::ThreadRef::current() }.send_events(OTHER);

        // return_all forces wait_any, and nothing of WAITED is pending, so
        // this wait is not satisfied.
        let mut context = WaitEvents::with_options(
            WAITED,
            EventOptions::return_all().union(EventOptions::NO_WAIT),
        );
        assert_eq!(context.wait(), 0);

        // OTHER is outside the waited set and must still be pending.
        let observer = WaitEvents::with_options(OTHER, EventOptions::wait_any());
        assert_eq!(observer.peek(), OTHER);

        // Once satisfied, return_all takes everything pending.
        unsafe { crate::thread::ThreadRef::current() }.send_events(WAITED);
        assert_eq!(context.wait(), WAITED | OTHER);
        assert_eq!(observer.peek(), 0);
    }

    /// A wait that may not suspend and is not satisfied keeps its events.
    /// Consuming them would report nothing to the caller while leaving no
    /// way to ask for them again.
    #[test_case]
    fn test_unsatisfied_no_wait_keeps_its_events() {
        const A: Events = 1 << 24;
        const B: Events = 1 << 25;

        unsafe { crate::thread::ThreadRef::current() }.send_events(A);

        // NO_WAIT without WAIT_ANY: wait_all semantics that never suspend.
        let mut context = WaitEvents::with_options(A | B, EventOptions::NO_WAIT);
        assert_eq!(context.wait(), 0);
        assert_eq!(context.peek(), A);

        // The rest arrives and the same context completes, which it could
        // not do had the first attempt taken A.
        unsafe { crate::thread::ThreadRef::current() }.send_events(B);
        assert_eq!(context.wait(), A | B);
        assert_eq!(context.peek(), 0);
    }

    /// Unit tests run in idle context, where a suspending wait panics.
    /// `try_wait` must not suspend even on a context whose options say
    /// nothing about blocking, and must report the unsatisfied case
    /// rather than as a completed wait.
    #[test_case]
    fn test_try_wait_does_not_suspend() {
        const ABSENT: Events = 1 << 20;

        // A plain blocking context: the syscall alone makes this non-blocking.
        let mut context = WaitEvents::with_events(ABSENT);
        match context.try_wait() {
            Err(TryWaitError::WouldBlock(available)) => assert_eq!(available & ABSENT, 0),
            Ok(_) => assert!(false),
        }
    }

    #[test_case]
    fn test_try_wait_takes_available_events() {
        const PRESENT: Events = 1 << 21;

        unsafe { crate::thread::ThreadRef::current() }.send_events(PRESENT);

        let mut context = WaitEvents::with_events(PRESENT);
        match context.try_wait() {
            Ok(received) => assert_eq!(received, PRESENT),
            Err(_) => assert!(false),
        }
        assert_eq!(context.peek(), 0);
    }

    /// A `wait_all` that matches only in part keeps what it collected.
    /// Reporting `WouldBlock` while consuming the partial set would drop
    /// events that no later wait could recover.
    #[test_case]
    fn test_try_wait_keeps_a_partial_wait_all() {
        const A: Events = 1 << 22;
        const B: Events = 1 << 23;

        unsafe { crate::thread::ThreadRef::current() }.send_events(A);

        let mut context = WaitEvents::with_events(A | B);
        match context.try_wait() {
            Err(TryWaitError::WouldBlock(available)) => assert_eq!(available & (A | B), A),
            Ok(_) => assert!(false),
        }
        // A stayed pending, so the wait is still reachable.
        assert_eq!(context.peek(), A);

        // Once the other half arrives, the same context completes.
        unsafe { crate::thread::ThreadRef::current() }.send_events(B);
        match context.try_wait() {
            Ok(received) => assert_eq!(received, A | B),
            Err(_) => assert!(false),
        }
        assert_eq!(context.peek(), 0);
    }

    #[test_case]
    fn test_should_wake() {
        // Test wait_all behavior (default)
        let context = WaitEvents::with_events(0b1010); // Wait for events 1 and 3
        assert!(!context.should_resume(0b0000)); // No events pending
        assert!(!context.should_resume(0b0010)); // Only event 1 pending
        assert!(!context.should_resume(0b1000)); // Only event 3 pending
        assert!(!context.should_resume(0b0111)); // Events 0,1,2 pending (missing event 3)
        assert!(context.should_resume(0b1010)); // Exact events 1,3 pending
        assert!(context.should_resume(0b1111)); // All events pending (includes 1,3)

        // Test wait_any behavior
        let context = WaitEvents::with_options(0b1010, EventOptions::wait_any()); // Wait for events 1 or 3
        assert!(!context.should_resume(0b0000)); // No events pending
        assert!(!context.should_resume(0b0101)); // Events 0,2 pending (neither 1 nor 3)
        assert!(context.should_resume(0b0010)); // Event 1 pending (matches)
        assert!(context.should_resume(0b1000)); // Event 3 pending (matches)
        assert!(context.should_resume(0b1010)); // Both events 1,3 pending
        assert!(context.should_resume(0b1111)); // All events pending

        // Test edge case: waiting for no events
        let context = WaitEvents::with_events(0b0000);
        assert!(context.should_resume(0b0000)); // Should wake immediately (wait for 0 events)
        assert!(context.should_resume(0b1111)); // Should still wake (0 events are available)

        // Test single event scenarios
        let context = WaitEvents::with_events(0b0001); // Wait for event 0
        assert!(!context.should_resume(0b0000)); // Event 0 not pending
        assert!(!context.should_resume(0b1110)); // Events 1,2,3 pending (missing event 0)
        assert!(context.should_resume(0b0001)); // Event 0 pending
        assert!(context.should_resume(0b1111)); // All events pending (includes event 0)
    }

    #[test_case]
    fn test_event_options_builder_basic() {
        // Test basic builder patterns
        let opts1 = EventOptions::builder().wait_any().build();
        assert!(opts1.wait_any_enabled());
        assert!(!opts1.no_wait_enabled());
        assert!(!opts1.return_all_enabled());

        let opts2 = EventOptions::builder().wait_all().build();
        assert!(!opts2.wait_any_enabled()); // wait_all means WAIT_ANY flag is off
        assert!(!opts2.no_wait_enabled());
        assert!(!opts2.return_all_enabled());

        let opts3 = EventOptions::builder().return_all().build();
        assert!(opts3.wait_any_enabled()); // return_all forces wait_any
        assert!(opts3.return_all_enabled());
        assert!(!opts3.no_wait_enabled());
    }

    #[test_case]
    fn test_event_options_builder_combinations() {
        // Test valid combinations
        let opts1 = EventOptions::builder().wait_any().build();
        assert!(opts1.wait_any_enabled());
        assert!(!opts1.return_all_enabled());
        assert!(!opts1.no_wait_enabled());

        let opts2 = EventOptions::builder().wait_any().no_wait().build();
        assert!(opts2.wait_any_enabled());
        assert!(opts2.no_wait_enabled());
        assert!(!opts2.return_all_enabled());

        let opts3 = EventOptions::builder().return_all().no_wait().build();
        assert!(opts3.wait_any_enabled());
        assert!(opts3.return_all_enabled());
        assert!(opts3.no_wait_enabled());

        let opts4 = EventOptions::builder().wait_all().build();
        assert!(!opts4.wait_any_enabled());
        assert!(!opts4.return_all_enabled());
        assert!(!opts4.no_wait_enabled());
    }

    #[test_case]
    fn test_event_options_builder_equivalence() {
        // Test that builder produces same results as legacy constructors
        let legacy_wait_any = EventOptions::wait_any();
        let builder_wait_any = EventOptions::builder().wait_any().build();
        assert_eq!(legacy_wait_any, builder_wait_any);

        let legacy_wait_all = EventOptions::wait_all();
        let builder_wait_all = EventOptions::builder().wait_all().build();
        assert_eq!(legacy_wait_all, builder_wait_all);

        let legacy_no_wait = EventOptions::no_wait();
        let builder_no_wait = EventOptions::builder().wait_any().no_wait().build();
        assert_eq!(legacy_no_wait, builder_no_wait);

        let legacy_return_all = EventOptions::return_all();
        let builder_return_all = EventOptions::builder().return_all().build();
        assert_eq!(legacy_return_all, builder_return_all);
    }

    #[test_case]
    fn test_event_options_builder_type_safety() {
        // These should compile fine
        let _valid1 = EventOptions::builder().wait_any().build();
        let _valid2 = EventOptions::builder().wait_any().return_all().build();
        let _valid3 = EventOptions::builder().return_all().no_wait().build();
        let _valid4 = EventOptions::builder().wait_all().build();

        // Build with defaults
        let _valid5 = EventOptions::builder().build();

        // The following would NOT compile due to typestate constraints:
        // let _invalid1 = EventOptions::builder().wait_all().no_wait().build(); // no_wait requires wait_any
        // let _invalid2 = EventOptions::builder().wait_all().return_all().build(); // return_all requires wait_any

        let _intermediate = EventOptions::builder().wait_any();
        // _intermediate.return_all(); // This would not compile

        let _intermediate = EventOptions::builder().return_all();
    }

    #[test_case]
    fn test_event_options_builder_chaining() {
        // Test various chaining orders
        let opts1 = EventOptions::builder().wait_any().no_wait().build();
        assert!(opts1.wait_any_enabled());
        assert!(opts1.no_wait_enabled());
        assert!(!opts1.return_all_enabled());

        let opts2 = EventOptions::builder().return_all().no_wait().build();
        assert!(opts2.wait_any_enabled()); // forced by return_all
        assert!(opts2.return_all_enabled());
        assert!(opts2.no_wait_enabled());
    }
}
