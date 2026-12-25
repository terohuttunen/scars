//! Hardware Abstraction Layer (HAL) for the SCARS kernel.
//!
//! This crate provides a set of traits that define the interface between the SCARS kernel
//! and the underlying hardware. It enables the kernel to be portable across different
//! hardware platforms while maintaining consistent behavior.
//!
//! # Architecture Support
//!
//! The HAL is designed to support multiple architectures:
//! - Cortex-M (ARM) through `scars-khal-stm32f4`
//! - RISC-V through `scars-khal-e310x`
//! - Simulator through `scars-khal-sim`
//!
//! # Key Components
//!
//! - [`InterruptController`]: Manages interrupt handling, priorities, and masking
//!   - Priority-based interrupt handling
//!   - Interrupt threshold control
//!   - Interrupt claiming and completion
//!
//! - [`AlarmClockController`]: Provides timing and scheduling capabilities
//!   - Monotonic clock with configurable frequency
//!   - Wakeup timer functionality
//!
//! - [`CoreController`]: Controls per-core execution and identifies the
//!   calling core
//!   - Thread context management
//!   - System call handling
//!   - Error and exception handling
//!   - Service call mechanism for deferred kernel operations
//!   - Per-core identity (`current_core_id`, `NUM_CORES`), cross-core
//!     service-call dispatch (`pend_service_call_on`) and the global
//!     lock that excludes the other cores (`acquire_global_lock`)
//!
//! - [`HardwareAbstractionLayer`]: Combines all controllers into a single interface
//!
//! # Callbacks and Kernel Integration
//!
//! The HAL calls into the kernel through several callback functions at specific points:
//!
//! - [`kernel_wakeup_handler`]: Called by the HAL when the alarm timer triggers
//!   - Implemented by the kernel to handle wakeup events
//!   - Called from interrupt context
//!   - Used for scheduling and timer management
//!
//! - [`kernel_interrupt_handler`]: Called by the HAL when an interrupt is pending
//!   - Implemented by the kernel to handle interrupts
//!   - Called from interrupt context
//!   - The kernel claims and completes interrupts
//!
//! - [`kernel_syscall_handler`]: Called by the HAL when a system call is made
//!   - Implemented by the kernel to handle system calls
//!   - Called from thread context
//!   - Processes system call requests from user threads
//!
//! - [`kernel_exception_handler`]: Called by the HAL when a hardware exception occurs
//!   - Implemented by the kernel to handle faults
//!   - Called from exception context
//!   - Handles platform-independent error processing
//!
//! - [`kernel_service_call_handler`]: Called by the HAL when a service call executes
//!   - Implemented by the kernel to handle deferred operations
//!   - Called when execution flow allows (typically at lowest interrupt priority)
//!   - Used for event processing and context switching
//!
//! - [`KernelCallbacks::start_kernel`]: Called by the khal's entry point of each core
//!   - Implemented by the kernel to install the core's scheduler and run its idle thread
//!   - Called once per core; on the default core after the khal has brought up the
//!     hardware
//!   - Does not return
//!
//! # System Startup
//!
//! The system startup sequence follows these steps:
//!
//! 1. HAL initialization: the khal's entry point of the default core
//!    brings up the hardware the kernel takes, then calls
//!    [`KernelCallbacks::start_kernel`]:
//!    - Configures clocks and timers
//!    - Sets up interrupt handling
//!    - Launches the other cores, whose entry points call
//!      [`KernelCallbacks::start_kernel`]
//!
//! 2. Kernel startup:
//!    - The kernel is started and performs its initialization
//!    - Sets up its internal structures
//!    - Initializes the idle thread
//!    - Calls `start_first_thread` to begin execution
//!
//! 3. First thread execution:
//!    ```rust
//!    unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
//!        // Initialize thread context
//!        // Set up stack and registers
//!        // Start execution
//!    }
//!    ```
//!    - Sets up the idle thread context
//!    - Transfers control to the first thread
//!    - The system is now running
//!
//! # Safety
//!
//! This crate is marked as `#![no_std]` and is designed for use in bare-metal environments.
//! Implementations must ensure:
//! - Thread safety and proper synchronization when accessing hardware resources
//! - Proper interrupt handling and masking
//! - Safe context switching
//! - Proper error handling for faults
//!
//! # Interrupt Priority Handling
//!
//! The kernel HAL must guarantee that no hardware interrupts below or at the interrupt threshold
//! are serviced concurrently. This is achieved through the interrupt priority system:
//!
//! - Interrupts with priority less than or equal to the threshold are blocked
//! - Only interrupts with priority higher than the threshold will be serviced
//!
//! The HAL must ensure that:
//! 1. The interrupt threshold is properly maintained across context switches
//! 2. Interrupt priorities are correctly mapped to hardware priority levels
//! 3. No interrupt below the threshold can preempt an interrupt above the threshold
//!
//! When implementing the HAL, you must:
//! - Store the interrupt threshold in the thread context
//! - Restore the threshold when switching contexts
//! - Check interrupt priorities against the threshold before servicing, if
//!   not implemented on hardware.
//!
//! # Usage
//!
//! To use this crate, implement the required traits for your target hardware. Here's a comprehensive example:
//!
//! ```rust
//! use scars_khal::{
//!     HardwareAbstractionLayer,
//!     InterruptController,
//!     AlarmClockController,
//!     CoreController,
//!     Fault,
//!     GetInterruptNumber,
//!     ContextInfo,
//! };
//! use scars_fault::Fault;
//!
//! // Define your hardware-specific error type
//! #[derive(Debug, Fault)]
//! enum HardwareError {
//!     #[fault("Invalid interrupt number: {number}")]
//!     InvalidInterrupt { number: u16 },
//!     #[fault("Invalid priority level: {level}")]
//!     InvalidPriority { level: u8 },
//!     #[fault("Timer configuration error: {reason}")]
//!     TimerError { reason: &'static str },
//!     #[fault("Context switch error: {reason}")]
//!     ContextError { reason: &'static str },
//! }
//!
//! // Define your interrupt claim type
//! struct InterruptClaim {
//!     interrupt_number: u16,
//! }
//!
//! impl GetInterruptNumber for InterruptClaim {
//!     fn get_interrupt_number(&self) -> u16 {
//!         self.interrupt_number
//!     }
//! }
//!
//! // Define your thread stack memory, aligned to the stack pointer's
//! // alignment
//! #[repr(C, align(8))]
//! struct StackMemory<const SIZE: usize>([u8; SIZE]);
//!
//! // Define your thread context type
//! struct ThreadContext {
//!     stack_top: *const u8,
//! }
//!
//! impl ContextInfo for ThreadContext {
//!     fn stack_top_ptr(&self) -> *const u8 {
//!         self.stack_top
//!     }
//!
//!     unsafe fn init(
//!         name: &'static str,
//!         main_fn: *const (),
//!         argument: Option<*const u8>,
//!         stack_ptr: *const u8,
//!         stack_size: usize,
//!         context: *mut Self,
//!     ) {
//!         (*context).stack_top = stack_ptr;
//!     }
//! }
//!
//! // Define your hardware abstraction layer
//! struct MyHardware {
//!     // Add hardware-specific fields
//! }
//!
//! // Implement InterruptController
//! impl InterruptController for MyHardware {
//!     const MAX_INTERRUPT_PRIORITY: usize = 7;
//!     const MAX_INTERRUPT_NUMBER: usize = 32;
//!     const KERNEL_INTERRUPTS: &'static [u16] = &[];
//!     type InterruptClaim = InterruptClaim;
//!
//!     fn get_interrupt_priority(interrupt_number: u16) -> u8 {
//!         0
//!     }
//!
//!     unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8 {
//!         0
//!     }
//!
//!     unsafe fn claim_interrupt() -> Self::InterruptClaim {
//!         InterruptClaim { interrupt_number: 0 }
//!     }
//!
//!     unsafe fn complete_interrupt(claim: Self::InterruptClaim) {
//!     }
//!
//!     fn enable_interrupt(interrupt_number: u16) {
//!     }
//!
//!     fn disable_interrupt(interrupt_number: u16) {
//!     }
//!
//!     fn get_interrupt_threshold() -> u8 {
//!         0
//!     }
//!
//!     unsafe fn set_interrupt_threshold(threshold: u8) {
//!     }
//!
//!     fn interrupt_status() -> bool {
//!         false
//!     }
//!
//!     unsafe fn acquire_local_lock() {
//!     }
//!
//!     unsafe fn release_local_lock() {
//!     }
//!
//!     fn local_lock_depth() -> u32 {
//!         0
//!     }
//! }
//!
//! // Implement AlarmClockController
//! impl AlarmClockController for MyHardware {
//!     const TICK_FREQ_HZ: u64 = 1_000_000;
//!     const ALARM_PRIORITY: u8 = 0;
//!
//!     fn clock_ticks() -> u64 {
//!         0
//!     }
//!
//!     fn set_wakeup(at: Option<u64>) {
//!     }
//! }
//!
//! // Implement CoreController
//! impl CoreController for MyHardware {
//!     type StackMemory<const SIZE: usize> = StackMemory<SIZE>;
//!     const MIN_STACK_SIZE: usize = 0;
//!     type Context = ThreadContext;
//!     type HardwareError = HardwareError;
//!     const SERVICE_CALL_PRIORITY: Option<u8> = None;
//!
//!     const NUM_CORES: usize = 1;
//!
//!     fn current_core_id() -> u8 { 0 }
//!
//!     fn pend_service_call_on(_core: u8) {}
//!
//!     unsafe fn start_first_thread(idle_context: *mut Self::Context) -> ! {
//!         loop {}
//!     }
//!
//!     fn on_abort() -> ! {
//!         loop {}
//!     }
//!
//!     fn on_exit(exit_code: i32) -> ! {
//!         loop {}
//!     }
//!
//!     fn on_fault(report: &FaultReport<'_, Self>) -> ! {
//!         loop {}
//!     }
//!
//!     fn on_idle() {
//!     }
//!
//!     unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
//!         0
//!     }
//!
//!     fn current_thread_context() -> *const Self::Context {
//!         core::ptr::null()
//!     }
//!
//!     unsafe fn set_current_thread_context(context: *const Self::Context) {
//!     }
//! }
//!
//! // Implement HardwareAbstractionLayer
//! impl HardwareAbstractionLayer for MyHardware {
//!     const NAME: &'static str = "My Hardware";
//! }
//!
//! // Entry point of the default core
//! #[no_mangle]
//! fn main() -> ! {
//!     // Bring up the hardware the kernel takes.
//!     unsafe { MyHardware::start_kernel() }
//! }
//!
//! // Hardware-specific interrupt handler
//! #[no_mangle]
//! unsafe extern "C" fn interrupt_handler() {
//!     unsafe { MyHardware::kernel_interrupt_handler() };
//! }
//!
//! // Hardware-specific timer handler
//! #[no_mangle]
//! unsafe extern "C" fn timer_handler() {
//!     unsafe { MyHardware::kernel_wakeup_handler() };
//! }
//!
//! // Hardware-specific syscall handler
//! #[no_mangle]
//! unsafe extern "C" fn syscall_handler(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
//!     unsafe { MyHardware::kernel_syscall_handler(id, arg0, arg1, arg2) }
//! }
//! ```
//!
//! # Error Handling
//!
//! The crate uses the [`Fault`] trait for handling fatal errors.
//! Implementations should provide meaningful error information and handle errors
//! appropriately for their platform.

#![no_std]
pub mod callbacks;
pub mod clock;
pub mod fault;
pub use callbacks::KernelCallbacks;
pub use fault::{FaultContext, FaultReport, KernelState};
pub use scars_fault::{Fault, FaultCode, FaultInfo};

pub trait GetInterruptNumber {
    fn get_interrupt_number(&self) -> u16;
}

/// Trait for interrupt controllers.
///
/// This trait provides a set of methods for managing interrupts, including
/// querying and setting interrupt priorities, claiming and completing interrupts,
/// and enabling and disabling interrupts.
///
/// Implementations of this trait must be thread-safe.
pub trait InterruptController: Sync {
    /// The highest interrupt priority. Interrupt priorities run from 0 to
    /// `MAX_INTERRUPT_PRIORITY`, and a threshold masks each of them.
    const MAX_INTERRUPT_PRIORITY: usize;

    /// The maximum interrupt number.
    ///
    /// This constant defines the highest possible interrupt number.
    /// This has effect on the sizes of internal kernel data structures.
    const MAX_INTERRUPT_NUMBER: usize;

    /// The interrupt numbers the khal dispatches to the kernel itself, on
    /// any core: the kernel alarm's line, a cross-core doorbell. Each
    /// stays at the priority the khal gives it, and the kernel attaches
    /// no interrupt handler to it.
    const KERNEL_INTERRUPTS: &'static [u16];

    type InterruptClaim: GetInterruptNumber;

    /// Returns the current priority level of the specified interrupt.
    ///
    /// # Arguments
    ///
    /// * `interrupt_number` - The interrupt number to query the priority for.
    ///
    /// # Returns
    ///
    /// The priority level of the interrupt as a `u8`, where higher values indicate higher priority.
    fn get_interrupt_priority(interrupt_number: u16) -> u8;

    /// Sets the priority level for the specified interrupt.
    ///
    /// # Arguments
    ///
    /// * `interrupt_number` - The interrupt number to set the priority for.
    /// * `prio` - The new priority level to set, where higher values indicate higher priority.
    ///
    /// # Returns
    ///
    /// The previous priority level of the interrupt as a `u8`.
    ///
    /// # Safety
    ///
    /// The line has no attached handler, or `prio` is the priority of
    /// the handler attached to it: a ceiling excludes the handlers at or
    /// below it by their priorities.
    unsafe fn set_interrupt_priority(interrupt_number: u16, prio: u8) -> u8;

    /// Claims the highest priority pending interrupt.
    ///
    /// Returns a claim object that must be used to complete the interrupt
    /// handling with [`complete_interrupt`]. This function is called by the
    /// kernel interrupt handler when an interrupt is pending.
    ///
    /// # Example
    ///
    /// ```rust
    /// let claim = unsafe { hal.claim_interrupt() };
    /// // handle the interrupt
    /// unsafe { hal.complete_interrupt(claim) };
    /// ```
    ///
    /// The claim object contains the interrupt number of the claimed interrupt.
    ///
    /// # Safety
    ///
    /// Called once per interrupt taken, at the entry of its dispatch; the
    /// claim passes to [`complete_interrupt`] at the end of that dispatch.
    unsafe fn claim_interrupt() -> Self::InterruptClaim;

    /// Completes the interrupt handling for the specified claim.
    ///
    /// # Arguments
    ///
    /// * `claim` - The claim object returned by [`claim_interrupt`].
    ///
    /// # Safety
    ///
    /// `claim` is the claim of the dispatch this call ends: the last one
    /// taken on this core and not yet completed.
    unsafe fn complete_interrupt(claim: Self::InterruptClaim);

    /// Enables the specified interrupt.
    ///
    /// # Arguments
    ///
    /// * `interrupt_number` - The interrupt number to enable.
    fn enable_interrupt(interrupt_number: u16);

    /// Disables the specified interrupt.
    ///
    /// # Arguments
    ///
    /// * `interrupt_number` - The interrupt number to disable.
    fn disable_interrupt(interrupt_number: u16);

    /// Returns the current interrupt priority threshold, as
    /// [`set_interrupt_threshold`](Self::set_interrupt_threshold) takes
    /// it. Returns the value last set, for every `None` and every
    /// `Some(t)` with `t` up to `MAX_INTERRUPT_PRIORITY`.
    fn get_interrupt_threshold() -> Option<u8>;

    /// Sets the interrupt priority threshold of the calling core.
    ///
    /// `Some(t)` blocks the interrupts with priority `t` or lower and
    /// services those above it; `t` is at most `MAX_INTERRUPT_PRIORITY`.
    /// `None` blocks no interrupt. The service call runs at the lowest
    /// priority, so every `Some` blocks it too.
    ///
    /// # Safety
    ///
    /// `threshold` is no lower than the interrupt ceiling held by the
    /// context that runs on this core when the call returns: a lower one
    /// services handlers that ceiling excludes.
    unsafe fn set_interrupt_threshold(threshold: Option<u8>);

    /// Returns the current interrupt status.
    ///
    /// # Returns
    ///
    /// `true` if interrupts are currently enabled, `false` otherwise.
    fn interrupt_status() -> bool;

    /// Takes the local lock, which excludes the other contexts of the
    /// calling core: masks the core's interrupts and counts the nesting.
    /// The outermost acquisition saves whether interrupts were enabled
    /// and masks them, which holds off that core's interrupts and its
    /// service call; the other cores keep running. Each acquisition pairs
    /// with one [`release_local_lock`](Self::release_local_lock) on the
    /// same core, and the pairs may interleave: the count decides when
    /// interrupts are unmasked, whatever order the pairs close in. Any
    /// context.
    ///
    /// # Safety
    /// The caller pairs the call with one later
    /// [`release_local_lock`](Self::release_local_lock) on the same core,
    /// before the core switches threads.
    unsafe fn acquire_local_lock();

    /// Releases one acquisition of the local lock. The outermost release
    /// restores the interrupt state the outermost
    /// [`acquire_local_lock`](Self::acquire_local_lock) saved. Panics when
    /// the calling core does not hold the lock.
    ///
    /// # Safety
    /// The call pairs with an earlier
    /// [`acquire_local_lock`](Self::acquire_local_lock) on the same core
    /// that no other release has paired with: an unpaired release ends
    /// another holder's lock early.
    unsafe fn release_local_lock();

    /// The calling core's local-lock nesting: its
    /// [`acquire_local_lock`](Self::acquire_local_lock) calls that no
    /// [`release_local_lock`](Self::release_local_lock) has paired with.
    /// Any context.
    fn local_lock_depth() -> u32;
}

pub type Ticks = u64;

pub trait AlarmClockController: Sync {
    /// Timer frequency as Ticks per second
    const TICK_FREQ_HZ: Ticks;

    /// The interrupt priority of the kernel alarm: every threshold
    /// `Some(t)` with `t` at or above it masks the alarm.
    const ALARM_PRIORITY: u8;

    /// Monotonously growing tick counter since some earlier epoch
    fn clock_ticks() -> Ticks;

    /// Set the wakeup time for the alarm clock.
    ///
    /// If `at` is `None`, the wakeup is disabled.
    fn set_wakeup(at: Option<Ticks>);
}

pub trait ContextInfo {
    /// Get the stack top pointer.
    ///
    /// Updated by the HAL when the thread is switched out.
    ///
    /// # Returns
    ///
    /// The stack top pointer as a `*const u8`.
    fn stack_top_ptr(&self) -> *const u8;

    /// Initialize the context.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the thread.
    /// * `main_fn` - The main function of the thread.
    /// * `argument` - The argument of the thread.
    /// * `stack_ptr` - The stack pointer of the thread.
    /// * `stack_size` - Bytes of the stack below `stack_ptr`, down to the
    ///   low end of its allocation.
    /// * `context` - The context of the thread.
    unsafe fn init(
        name: &'static str,
        main_fn: *const (),
        argument: Option<*const u8>,
        stack_ptr: *const u8,
        stack_size: usize,
        context: *mut Self,
    );

    /// The program counter the thread resumes at, read from the context
    /// of a thread that is switched out; `None` from a khal that keeps no
    /// saved program counter. Reads the thread's stack where the context
    /// keeps the program counter there.
    ///
    /// # Safety
    /// The context is initialized by [`init`](Self::init) and its thread is
    /// switched out.
    unsafe fn saved_pc(&self) -> Option<usize> {
        None
    }
}

/// Trait for flow controllers.
///
/// This trait provides a set of methods for controlling the execution flow
/// of the kernel.
/// Identifier of the core that runs `init` and owns the single existing
/// scheduler on single-core platforms. Used as the default value for the
/// `CORE` const generic on every thread and lock type, so user code that
/// doesn't care about core affinity behaves as if pinned to this core.
pub const DEFAULT_CORE: u8 = 0;

pub trait CoreController: Sync {
    /// The memory of a thread stack of `SIZE` bytes: at least `SIZE`
    /// bytes, at one alignment for every `SIZE`, the alignment of each
    /// thread stack's low end. The kernel uses its bytes as the stack and
    /// constructs no value of it.
    type StackMemory<const SIZE: usize>;
    /// Bytes [`ContextInfo::init`] writes below `stack_ptr` before the
    /// thread runs. Every stack passed to `init` holds at least this
    /// many bytes below `stack_ptr`.
    const MIN_STACK_SIZE: usize;
    /// How the khal checks the low end of each thread stack on the
    /// stack's core while the stack's thread runs there, and the bytes
    /// the kernel reserves there for the check. `stack_ptr - stack_size`
    /// is the low end of the stack [`ContextInfo::init`] receives.
    ///
    /// - `None`: the khal checks nothing. The kernel keeps a canary at the
    ///   low end and checks it when the thread is switched out.
    /// - `Some(0)`: a stack limit. The khal faults the thread's stack
    ///   pointer moving below `stack_ptr - stack_size`, before a write
    ///   below that address.
    /// - `Some(n)`: a guard. The khal faults any access from the thread to
    ///   the lowest `n` bytes of the stack, from `stack_ptr - stack_size`
    ///   up. `n` is a multiple of the alignment of
    ///   [`StackMemory`](Self::StackMemory); the guard starts aligned to
    ///   it and lies below the stack's
    ///   [`MIN_STACK_SIZE`](Self::MIN_STACK_SIZE) bytes, and the kernel
    ///   reads or writes none of its bytes.
    ///
    /// The kernel keeps no canary on a stack the khal checks.
    const STACK_GUARD_SIZE: Option<usize> = None;
    /// Bytes of each core's idle thread stack, which runs the
    /// application's `init` and the idle hook, when the build environment
    /// sets no `SCARS_IDLE_STACK_SIZE`. Holds the stack's canary and
    /// [`MIN_STACK_SIZE`](Self::MIN_STACK_SIZE).
    const DEFAULT_IDLE_THREAD_STACK_SIZE: usize = 1024;
    type Context: ContextInfo;
    type HardwareError: Fault;

    /// The interrupt priority the service call runs at. `Some(p)`: the
    /// interrupt controller runs it at priority `p`, and masks the
    /// interrupts at or below the priority of the handler it runs,
    /// whatever the threshold. `None`: the service call runs below every
    /// interrupt priority, and the threshold alone masks interrupts:
    /// [`claim_interrupt`](InterruptController::claim_interrupt) raises
    /// it to the claimed interrupt's priority for its handler.
    const SERVICE_CALL_PRIORITY: Option<u8>;

    /// Number of independently scheduled cores on the platform.
    ///
    /// Must be at least 1. The kernel allocates per-core state of this
    /// size at compile time, so this is fixed for a given target.
    const NUM_CORES: usize;

    /// Identifier of the core executing the calling context.
    ///
    /// The returned value is in `0..NUM_CORES`. It is stable within a
    /// single execution context (thread body or interrupt handler) and
    /// changes only across context switches that migrate execution to
    /// a different core. Single-core platforms always return `0`.
    fn current_core_id() -> u8;

    /// Asynchronously request a service-call dispatch on `core`.
    ///
    /// The target core observes the request at its next service-call
    /// dispatch point. `core` may equal [`current_core_id`], in which
    /// case the effect is identical to [`pend_service_call`]. Any
    /// context; never blocks. Requests made before the target's
    /// dispatch may merge into it.
    ///
    /// [`current_core_id`]: Self::current_core_id
    /// [`pend_service_call`]: Self::pend_service_call
    fn pend_service_call_on(core: u8);

    /// Takes the global lock, which excludes every other core, spinning
    /// while another core holds it. Re-entrant on the holding core: each
    /// acquisition pairs with one
    /// [`release_global_lock`](Self::release_global_lock), and the
    /// outermost release frees the lock.
    ///
    /// An implementation that provides the `critical-section`
    /// implementation builds it on this lock, so a critical section and
    /// every other holder of the lock exclude each other across cores.
    /// The default, for a single-core platform, does nothing; with
    /// `NUM_CORES` above 1, the defaults of the global lock fail to
    /// build where the kernel uses them.
    ///
    /// # Safety
    /// The caller holds the local lock
    /// ([`InterruptController::acquire_local_lock`]) from before the
    /// acquisition until after the matching release, so no other context
    /// of the core enters the re-entrant lock in between, and pairs the
    /// call with one later
    /// [`release_global_lock`](Self::release_global_lock) on the same
    /// core.
    unsafe fn acquire_global_lock() {
        const {
            assert!(
                Self::NUM_CORES == 1,
                "a multi-core platform implements the global lock"
            )
        };
    }

    /// Takes the global lock unless another core holds it; see
    /// [`acquire_global_lock`](Self::acquire_global_lock). `false` when
    /// another core holds it, and nothing is taken. The default returns
    /// `true`, for a single-core platform alone.
    ///
    /// # Safety
    /// As [`acquire_global_lock`](Self::acquire_global_lock), for a call
    /// that returns `true`; one that returns `false` pairs with nothing.
    unsafe fn try_acquire_global_lock() -> bool {
        const {
            assert!(
                Self::NUM_CORES == 1,
                "a multi-core platform implements the global lock"
            )
        };
        true
    }

    /// Releases one acquisition of the global lock; see
    /// [`acquire_global_lock`](Self::acquire_global_lock). The default
    /// does nothing, for a single-core platform alone.
    ///
    /// # Safety
    /// The call pairs with an earlier acquisition on the same core that
    /// no other release has paired with, and the caller still holds the
    /// local lock: an unpaired release frees the lock inside another
    /// holder's section.
    unsafe fn release_global_lock() {
        const {
            assert!(
                Self::NUM_CORES == 1,
                "a multi-core platform implements the global lock"
            )
        };
    }

    /// Start the first thread.
    ///
    /// This function is called when the kernel is started. It should start the
    /// first thread of the kernel. This is called after kernel initialization
    /// is complete. Execution is started in the context of the idle thread.
    ///
    /// # Arguments
    ///
    /// * `idle_context` - The context of the idle thread.
    ///
    /// # Returns
    ///
    /// This function never returns.
    ///
    /// # Safety
    ///
    /// `idle_context` points at the idle thread's context, initialized by
    /// [`ContextInfo::init`] and valid for the rest of the program. Called
    /// once per core, by its startup, after the kernel's initialization.
    unsafe fn start_first_thread(idle_context: *mut Self::Context) -> !;

    /// Called when the kernel is aborted.
    ///
    /// This function is called when the kernel is aborted. It should not return.
    fn on_abort() -> !;

    /// Called when the kernel is exiting.
    ///
    /// This function is called when the kernel is exiting. It should not return.
    ///
    /// # Arguments
    ///
    /// * `exit_code` - The exit code of the kernel.
    fn on_exit(exit_code: i32) -> !;

    /// Called when an unrecoverable fault occurs, on the faulting core
    /// with its interrupts masked.
    ///
    /// Reports `report`: the fault, its location, and the kernel's state
    /// read through [`FaultReport::kernel`], with the platform's own state
    /// beside them (captured registers, MCAUSE/MEPC, etc.). Ends the run
    /// as [`on_exit`](Self::on_exit) with the fault code's
    /// [`FaultCode::exit_code`].
    fn on_fault(report: &FaultReport<'_, Self>) -> !;

    /// Called by the kernel when the idle thread is running.
    ///
    /// It can be used to implement a low-power mode or other idle tasks.
    /// On ARM this calls `wfi` to enter a low-power mode, and on simulator
    /// it calls pthread_yield.
    fn on_idle();

    /// Called from the thread context when a system call is made.
    ///
    /// # Arguments
    ///
    /// * `id` - The ID of the system call.
    /// * `arg0` - The first argument of the system call.
    /// * `arg1` - The second argument of the system call.
    /// * `arg2` - The third argument of the system call.
    ///
    /// # Returns
    ///
    /// The return value of the system call.
    ///
    /// # Safety
    ///
    /// The arguments are the ones the kernel's syscall handler takes for
    /// `id`: a pointer argument points at a live value of the type `id`
    /// names, which nothing else accesses until the call returns.
    unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize;

    /// The context the last `set_current_thread_context` on this core
    /// installed; null before `start_first_thread`.
    fn current_thread_context() -> *const Self::Context;

    /// Set the current thread context.
    ///
    /// # Arguments
    ///
    /// * `context` - The context of the current thread.
    ///
    /// # Safety
    ///
    /// `context` points at the context of the thread that runs on this
    /// core from the call on, valid while that thread is current.
    unsafe fn set_current_thread_context(context: *const Self::Context);

    /// Pend a service call for deferred kernel operations.
    ///
    /// This is an asynchronous mechanism for the kernel to defer operations
    /// like event processing and context switching. The service call will
    /// execute when the execution flow allows it (typically when interrupt
    /// processing completes and execution returns to the lowest priority level).
    fn pend_service_call();

    /// Clear the pending service call.
    ///
    /// Called by the kernel service call handler after processing is complete.
    /// This may be called automatically by hardware or manually by software
    /// depending on the platform implementation.
    fn clear_service_call();
}

/// Registers the `critical-section` implementation of the khal whose HAL
/// type is `$hal`, built on its local and global locks.
///
/// Acquisition takes the local lock with
/// [`InterruptController::acquire_local_lock`], then the global lock with
/// [`CoreController::acquire_global_lock`]; release gives both back in
/// reverse. The local lock is counted with the kernel's acquisitions, so
/// the last release on a core unmasks interrupts, whatever order sections
/// and kernel guards close in; the global lock excludes the other cores,
/// and the kernel's spin locks take the same lock. The restore token is `()`: the invoking khal depends on
/// `critical-section` with no restore-state feature, and no other crate in
/// the build registers an implementation. Invoked once, at the khal's
/// crate root.
#[macro_export]
macro_rules! critical_section_impl {
    ($hal:ty) => {
        struct KhalCriticalSection;
        ::critical_section::set_impl!(KhalCriticalSection);

        // SAFETY: `acquire` returns with the local and global locks held,
        // which exclude the core's interrupts until the core's last local
        // release and the other cores until the outermost `release`.
        unsafe impl ::critical_section::Impl for KhalCriticalSection {
            unsafe fn acquire() -> ::critical_section::RawRestoreState {
                // SAFETY: `critical-section` pairs every acquisition with
                // one `release` on the same core, which releases the lock.
                unsafe { <$hal as $crate::InterruptController>::acquire_local_lock() };
                // SAFETY: the local lock is held until `release` releases
                // it after this acquisition's pair.
                unsafe { <$hal as $crate::CoreController>::acquire_global_lock() };
            }

            unsafe fn release(_token: ::critical_section::RawRestoreState) {
                // SAFETY: pairs with the global acquisition of the
                // matching `acquire`, under its local lock.
                unsafe { <$hal as $crate::CoreController>::release_global_lock() };
                // SAFETY: pairs with the acquisition of the matching `acquire`.
                unsafe { <$hal as $crate::InterruptController>::release_local_lock() };
            }
        }
    };
}

/// Defines the idle thread hooks of the khal whose HAL type is `$hal`,
/// one per listed core. The list is every core of the platform in order,
/// `0` to `NUM_CORES - 1`; any other list fails to compile.
///
/// Core `N`'s hook is `_scars_idle_thread_hook_N`, defined weak here as
/// [`CoreController::on_idle`]; a strong definition of the symbol
/// replaces it at link time. The kernel's idle thread of core `N` calls
/// `_scars_idle_thread_hook(N)`, defined here, which runs core `N`'s hook.
/// Invoked once, at the khal's crate root, which enables
/// `#![feature(linkage)]`.
#[macro_export]
macro_rules! idle_thread_hooks {
    ($hal:ty; $($core:literal),+ $(,)?) => {
        const _: () = {
            let cores = [$($core),+];
            assert!(
                cores.len() == <$hal as $crate::CoreController>::NUM_CORES,
                "idle_thread_hooks! lists every core of the platform",
            );
            let mut index = 0;
            while index < cores.len() {
                assert!(
                    cores[index] as usize == index,
                    "idle_thread_hooks! lists the cores in order from 0",
                );
                index += 1;
            }
        };

        /// Run the idle thread hook of `core`. Called by the kernel's idle
        /// thread of `core`, on that core.
        #[unsafe(no_mangle)]
        fn _scars_idle_thread_hook(core: u8) {
            match core {
                $(
                    $core => {
                        #[linkage = "weak"]
                        #[unsafe(export_name = concat!("_scars_idle_thread_hook_", $core))]
                        fn hook() {
                            <$hal as $crate::CoreController>::on_idle()
                        }
                        hook()
                    }
                )+
                _ => unreachable!("idle thread of a core idle_thread_hooks! does not list"),
            }
        }
    };
}

/// A platform's khal: its alarm clock, interrupt and core controllers.
pub trait HardwareAbstractionLayer:
    AlarmClockController + InterruptController + CoreController + Sync
{
    /// The platform's name.
    const NAME: &'static str;
}
