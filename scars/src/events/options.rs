//! How a wait selects and takes events.
//!
//! [`EventOptions`] carries three independent choices: whether one waited
//! event satisfies the wait or all of them (`WAIT_ANY`), whether the wait
//! may suspend (`NO_WAIT`), and whether completing it takes the whole
//! pending set, the reserved `EXECUTOR_WAKEUP_EVENT` excepted, or just the
//! waited events (`RETURN_ALL`).
//!
//! [`EventOptionsBuilder`] applies typestates so only meaningful
//! combinations exist: the wait mode is fixed by the first choice, and
//! the options that imply `wait_any` are unreachable from a `wait_all`
//! mode.

use bitflags::bitflags;
use core::fmt;

bitflags! {
    /// Event options controlling wait and clearing behavior.
    ///
    /// Use the builder pattern for compile-time safety:
    ///
    /// # Examples
    ///
    /// Basic usage with builder pattern:
    /// ```rust,ignore
    /// // Wait for any of the specified events (default waits for all)
    /// let opts = EventOptions::builder().wait_any().build();
    ///
    /// // Non-blocking check for any events
    /// let opts = EventOptions::builder().wait_any().no_wait().build();
    ///
    /// // Get all pending events and clear them
    /// let opts = EventOptions::builder().return_all().build();
    ///
    /// // Combined: return all events with no blocking
    /// let opts = EventOptions::builder().return_all().no_wait().build();
    /// ```
    ///
    /// The builder prevents invalid combinations at compile time:
    /// ```rust,ignore
    /// // This won't compile:
    /// // EventOptions::builder().wait_all().no_wait().build(); // no_wait requires wait_any
    /// ```
    ///
    /// Simple constructors:
    /// ```rust,ignore
    /// // Direct constructor methods
    /// let opts = EventOptions::wait_any();
    /// let opts = EventOptions::no_wait();
    ///
    /// // Manual flag combination (not recommended)
    /// let opts = EventOptions::WAIT_ANY | EventOptions::RETURN_ALL;
    /// ```
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct EventOptions: u8 {
        /// Wait for ANY event (vs ALL events - default)
        const WAIT_ANY = 0b0001;

        /// Don't block, return immediately (non-blocking check)
        const NO_WAIT = 0b0010;

        /// Return and clear every pending event but `EXECUTOR_WAKEUP_EVENT`
        const RETURN_ALL = 0b1000;
    }
}

impl Default for EventOptions {
    fn default() -> Self {
        Self::empty() // All flags off = wait for ALL events, blocking, clear unwanted
    }
}

impl EventOptions {
    /// Wait for ANY of the specified events
    ///
    /// For more complex combinations, use `EventOptions::builder().wait_any()...`
    pub const fn wait_any() -> Self {
        Self::builder().wait_any().build()
    }

    /// Wait for ALL of the specified events (default behavior)
    ///
    /// For more complex combinations, use `EventOptions::builder().wait_all()...`
    pub const fn wait_all() -> Self {
        Self::builder().wait_all().build()
    }

    /// Non-blocking check for events (implies WAIT_ANY)
    ///
    /// For more complex combinations, use `EventOptions::builder().wait_any().no_wait()...`
    pub const fn no_wait() -> Self {
        Self::builder().wait_any().no_wait().build()
    }

    /// Return and clear every pending event but `EXECUTOR_WAKEUP_EVENT`
    /// (implies WAIT_ANY)
    ///
    /// For more complex combinations, use `EventOptions::builder().return_all()...`
    pub const fn return_all() -> Self {
        Self::builder().return_all().build()
    }

    // Convenience accessors

    /// Check if waiting for ANY events (true) or ALL events (false)
    pub const fn wait_any_enabled(self) -> bool {
        self.contains(Self::WAIT_ANY)
    }

    /// Check if this is a non-blocking wait
    pub const fn no_wait_enabled(self) -> bool {
        self.contains(Self::NO_WAIT)
    }

    /// Check if every pending event but `EXECUTOR_WAKEUP_EVENT` is
    /// returned and cleared
    pub const fn return_all_enabled(self) -> bool {
        self.contains(Self::RETURN_ALL)
    }
}

// Typestate markers for EventOptions builder
pub(crate) mod event_options_state {
    pub struct Unset;
    pub struct WaitAny;
    pub struct WaitAll;
    pub struct NoWait;
    pub struct ReturnAll;
}

/// Builder for EventOptions with compile-time validation
///
/// Prevents invalid combinations, such as `no_wait()` from a `wait_all`
/// mode, at compile time.
///
/// # Examples
///
/// ```rust,ignore
/// // Basic patterns
/// let opts = EventOptions::builder().wait_any().build();
/// let opts = EventOptions::builder().wait_all().no_wait().build(); // Compile error!
///
/// // Valid combinations
/// let opts = EventOptions::builder().wait_any().no_wait().build();
/// let opts = EventOptions::builder().return_all().build(); // Implies wait_any
/// ```
pub struct EventOptionsBuilder<
    WaitMode = event_options_state::Unset,
    ClearMode = event_options_state::Unset,
    BlockMode = event_options_state::Unset,
> {
    options: EventOptions,
    _phantom: core::marker::PhantomData<(WaitMode, ClearMode, BlockMode)>,
}

impl<WaitMode, ClearMode, BlockMode> EventOptionsBuilder<WaitMode, ClearMode, BlockMode> {
    /// Finalize the options. Valid from every state: the typestates gate
    /// which transitions are reachable, not whether the result is usable.
    pub const fn build(self) -> EventOptions {
        self.options
    }
}

impl EventOptions {
    /// Create a new EventOptions builder
    pub const fn builder() -> EventOptionsBuilder {
        EventOptionsBuilder {
            options: EventOptions::empty(),
            _phantom: core::marker::PhantomData,
        }
    }
}

// Initial state - can choose any mode
impl EventOptionsBuilder {
    /// Wait for ANY of the specified events
    pub const fn wait_any(
        self,
    ) -> EventOptionsBuilder<
        event_options_state::WaitAny,
        event_options_state::Unset,
        event_options_state::Unset,
    > {
        EventOptionsBuilder {
            options: self.options.union(EventOptions::WAIT_ANY),
            _phantom: core::marker::PhantomData,
        }
    }

    /// Wait for ALL of the specified events (default behavior)
    pub const fn wait_all(
        self,
    ) -> EventOptionsBuilder<
        event_options_state::WaitAll,
        event_options_state::Unset,
        event_options_state::Unset,
    > {
        EventOptionsBuilder {
            options: self.options, // WAIT_ANY flag off means wait for all
            _phantom: core::marker::PhantomData,
        }
    }

    /// Return and clear every pending event but `EXECUTOR_WAKEUP_EVENT`
    /// (forces wait_any mode)
    pub const fn return_all(
        self,
    ) -> EventOptionsBuilder<
        event_options_state::WaitAny,
        event_options_state::ReturnAll,
        event_options_state::Unset,
    > {
        EventOptionsBuilder {
            options: self
                .options
                .union(EventOptions::RETURN_ALL)
                .union(EventOptions::WAIT_ANY),
            _phantom: core::marker::PhantomData,
        }
    }
}

// From WaitAny state
impl EventOptionsBuilder<event_options_state::WaitAny> {
    /// Return and clear every pending event but `EXECUTOR_WAKEUP_EVENT`
    pub const fn return_all(
        self,
    ) -> EventOptionsBuilder<
        event_options_state::WaitAny,
        event_options_state::ReturnAll,
        event_options_state::Unset,
    > {
        EventOptionsBuilder {
            options: self.options.union(EventOptions::RETURN_ALL),
            _phantom: core::marker::PhantomData,
        }
    }

    /// Non-blocking check for events
    pub const fn no_wait(
        self,
    ) -> EventOptionsBuilder<
        event_options_state::WaitAny,
        event_options_state::Unset,
        event_options_state::NoWait,
    > {
        EventOptionsBuilder {
            options: self.options.union(EventOptions::NO_WAIT),
            _phantom: core::marker::PhantomData,
        }
    }
}

// From WaitAll state - more restricted
impl EventOptionsBuilder<event_options_state::WaitAll> {
    // NOTE: no_wait() and return_all() are not available from WaitAll state
    // as they require WAIT_ANY semantics
}

impl<W> EventOptionsBuilder<W, event_options_state::ReturnAll, event_options_state::Unset> {
    /// Non-blocking check (only available with WaitAny mode)
    pub const fn no_wait(
        self,
    ) -> EventOptionsBuilder<W, event_options_state::ReturnAll, event_options_state::NoWait>
    where
        W: WaitAnyMode,
    {
        EventOptionsBuilder {
            options: self.options.union(EventOptions::NO_WAIT),
            _phantom: core::marker::PhantomData,
        }
    }
}

// Trait to constrain no_wait to WaitAny mode only
pub trait WaitAnyMode {}
impl WaitAnyMode for event_options_state::WaitAny {}

impl fmt::Display for EventOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The wait mode always prints, so every flag after it is preceded
        // by a separator.
        if self.contains(Self::WAIT_ANY) {
            write!(f, "WAIT_ANY")?;
        } else {
            write!(f, "WAIT_ALL")?;
        }

        for (flag, name) in [(Self::NO_WAIT, "NO_WAIT"), (Self::RETURN_ALL, "RETURN_ALL")] {
            if self.contains(flag) {
                write!(f, " | {name}")?;
            }
        }

        Ok(())
    }
}
