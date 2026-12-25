use crate::priority::InterruptPriority;
use scars_khal::FaultReport;
use scars_khal::*;
#[cfg(feature = "khal-e310x")]
pub use scars_khal_e310x as kernel_hal;
#[cfg(feature = "khal-esp32c6")]
pub use scars_khal_esp32c6 as kernel_hal;
#[cfg(feature = "khal-esp32s3")]
pub use scars_khal_esp32s3 as kernel_hal;
#[cfg(feature = "khal-nrf52840")]
pub use scars_khal_nrf52840 as kernel_hal;
#[cfg(feature = "khal-rp2350")]
pub use scars_khal_rp2350 as kernel_hal;
#[cfg(feature = "khal-sim")]
pub use scars_khal_sim as kernel_hal;
#[cfg(feature = "khal-stm32f0")]
pub use scars_khal_stm32f0 as kernel_hal;
#[cfg(feature = "khal-stm32f1")]
pub use scars_khal_stm32f1 as kernel_hal;
#[cfg(feature = "khal-stm32f4")]
pub use scars_khal_stm32f4 as kernel_hal;
#[cfg(feature = "khal-stm32h7")]
pub use scars_khal_stm32h7 as kernel_hal;
#[cfg(feature = "khal-test")]
pub use scars_khal_test as kernel_hal;

pub use kernel_hal::pac;

pub type Context = <kernel_hal::HAL as CoreController>::Context;

#[allow(dead_code)]
pub const MAX_INTERRUPT_NUMBER: usize =
    <kernel_hal::HAL as InterruptController>::MAX_INTERRUPT_NUMBER;
pub(crate) const KERNEL_INTERRUPTS: &[u16] =
    <kernel_hal::HAL as InterruptController>::KERNEL_INTERRUPTS;
pub(crate) const SERVICE_CALL_PRIORITY: Option<u8> =
    <kernel_hal::HAL as CoreController>::SERVICE_CALL_PRIORITY;
#[allow(dead_code)]
pub const MAX_INTERRUPT_PRIORITY: usize =
    <kernel_hal::HAL as InterruptController>::MAX_INTERRUPT_PRIORITY;
#[allow(dead_code)]
pub(crate) const TICK_FREQ_HZ: u64 = <kernel_hal::HAL as AlarmClockController>::TICK_FREQ_HZ;
pub(crate) const ALARM_PRIORITY: u8 = <kernel_hal::HAL as AlarmClockController>::ALARM_PRIORITY;

pub(crate) type StackMemory<const SIZE: usize> =
    <kernel_hal::HAL as CoreController>::StackMemory<SIZE>;
pub(crate) const MIN_STACK_SIZE: usize = <kernel_hal::HAL as CoreController>::MIN_STACK_SIZE;
pub(crate) const STACK_GUARD_SIZE: Option<usize> =
    <kernel_hal::HAL as CoreController>::STACK_GUARD_SIZE;
pub(crate) const DEFAULT_IDLE_THREAD_STACK_SIZE: usize =
    <kernel_hal::HAL as CoreController>::DEFAULT_IDLE_THREAD_STACK_SIZE;

#[allow(dead_code)]
pub const NUM_CORES: usize = <kernel_hal::HAL as CoreController>::NUM_CORES;

mod core_id;
pub use core_id::CoreId;

#[cfg(all(test, feature = "khal-test"))]
mod harness_tests;

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn pend_service_call_on(core: CoreId) {
    <kernel_hal::HAL as CoreController>::pend_service_call_on(core.as_u8())
}

/// Zero-sized proof that the bearer is executing on core `CORE`.
///
/// `CoreToken` is `!Send + !Sync`, so it cannot escape its producing thread or
/// interrupt handler. Within a single execution context the kernel does not
/// migrate execution between cores, so a key obtained from `current()` is
/// valid for the rest of that context.
///
/// Lock primitives accept `&CoreToken<'_, CORE>` on their `*_core` methods to
/// skip the wrong-core check, since the key already proves we are on the
/// right core.
pub struct CoreToken<'k, const CORE: CoreId> {
    _phantom: core::marker::PhantomData<*const &'k ()>,
}

impl<const CORE: CoreId> CoreToken<'_, CORE> {
    /// Acquire a `CoreToken` proving we are on core `CORE`.
    ///
    /// Triggers [`RuntimeError::WrongCore`] if `CoreId::current() != CORE`.
    #[inline]
    pub fn current<'k>() -> CoreToken<'k, CORE> {
        check_core(CORE);
        CoreToken {
            _phantom: core::marker::PhantomData,
        }
    }

    /// Construct a `CoreToken` without checking the current core.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that the calling context is executing on
    /// core `CORE`. Used at kernel callback boundaries after the dispatcher
    /// has matched `CoreId::current()`.
    #[inline(always)]
    pub unsafe fn new_unchecked<'k>() -> CoreToken<'k, CORE> {
        CoreToken {
            _phantom: core::marker::PhantomData,
        }
    }
}

/// Triggers [`RuntimeError::WrongCore`] if the calling core is not
/// `expected`.
#[inline(never)]
pub(crate) fn check_core(expected: CoreId) {
    if CoreId::current() != expected {
        crate::runtime_error!(crate::fault::RuntimeError::WrongCore);
    }
}

#[allow(dead_code)]
#[inline(always)]
pub fn clock_ticks() -> u64 {
    <kernel_hal::HAL as AlarmClockController>::clock_ticks()
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn set_alarm(at: Option<u64>) {
    <kernel_hal::HAL as AlarmClockController>::set_wakeup(at)
}

#[allow(dead_code)]
#[inline(always)]
pub fn get_interrupt_priority(interrupt_number: u16) -> u8 {
    <kernel_hal::HAL as InterruptController>::get_interrupt_priority(interrupt_number)
}

/// # Safety
/// As [`InterruptController::set_interrupt_priority`].
#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn set_interrupt_priority(
    interrupt_number: u16,
    prio: InterruptPriority,
) -> InterruptPriority {
    // SAFETY: the caller's contract.
    unsafe {
        <kernel_hal::HAL as InterruptController>::set_interrupt_priority(interrupt_number, prio)
    }
}

/// # Safety
/// As [`InterruptController::claim_interrupt`].
#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn claim_interrupt() -> <kernel_hal::HAL as InterruptController>::InterruptClaim {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as InterruptController>::claim_interrupt() }
}

/// # Safety
/// As [`InterruptController::complete_interrupt`].
#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn complete_interrupt(
    claim: <kernel_hal::HAL as InterruptController>::InterruptClaim,
) {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as InterruptController>::complete_interrupt(claim) }
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn enable_interrupt(interrupt_number: u16) {
    <kernel_hal::HAL as InterruptController>::enable_interrupt(interrupt_number)
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn disable_interrupt(interrupt_number: u16) {
    <kernel_hal::HAL as InterruptController>::disable_interrupt(interrupt_number)
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn get_interrupt_threshold() -> Option<u8> {
    <kernel_hal::HAL as InterruptController>::get_interrupt_threshold()
}

/// # Safety
/// As [`InterruptController::set_interrupt_threshold`].
#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn set_interrupt_threshold(threshold: Option<u8>) {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as InterruptController>::set_interrupt_threshold(threshold) };
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn interrupt_status() -> bool {
    <kernel_hal::HAL as InterruptController>::interrupt_status()
}

/// The calling core's local-lock nesting; see
/// [`InterruptController::local_lock_depth`].
#[inline(always)]
pub(crate) fn local_lock_depth() -> u32 {
    <kernel_hal::HAL as InterruptController>::local_lock_depth()
}

/// # Safety
/// As [`InterruptController::acquire_local_lock`].
#[inline(always)]
pub(crate) unsafe fn acquire_local_lock() {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as InterruptController>::acquire_local_lock() }
}

/// # Safety
/// As [`InterruptController::release_local_lock`].
#[inline(always)]
pub(crate) unsafe fn release_local_lock() {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as InterruptController>::release_local_lock() }
}

/// # Safety
/// As [`CoreController::acquire_global_lock`].
#[inline(always)]
pub(crate) unsafe fn acquire_global_lock() {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as CoreController>::acquire_global_lock() }
}

/// # Safety
/// As [`CoreController::try_acquire_global_lock`].
#[inline(always)]
pub(crate) unsafe fn try_acquire_global_lock() -> bool {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as CoreController>::try_acquire_global_lock() }
}

/// # Safety
/// As [`CoreController::release_global_lock`].
#[inline(always)]
pub(crate) unsafe fn release_global_lock() {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as CoreController>::release_global_lock() }
}

/// # Safety
/// As [`CoreController::start_first_thread`].
#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn start_first_thread(idle_context: *mut Context) -> ! {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as CoreController>::start_first_thread(idle_context) }
}

#[allow(dead_code)]
#[unsafe(export_name = "exit_scars")]
pub fn exit(exit_code: i32) -> ! {
    <kernel_hal::HAL as CoreController>::on_exit(exit_code)
}

#[allow(dead_code)]
#[inline(always)]
pub fn fault(report: &FaultReport<'_, kernel_hal::HAL>) -> ! {
    <kernel_hal::HAL as CoreController>::on_fault(report)
}

#[allow(dead_code)]
#[inline(always)]
pub fn idle() {
    <kernel_hal::HAL as CoreController>::on_idle()
}

/// # Safety
/// As [`CoreController::syscall`].
#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn syscall(id: usize, arg0: usize, arg1: usize, arg2: usize) -> usize {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as CoreController>::syscall(id, arg0, arg1, arg2) }
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn current_thread_context() -> *const Context {
    <kernel_hal::HAL as CoreController>::current_thread_context()
}

/// # Safety
/// As [`CoreController::set_current_thread_context`].
#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn set_current_thread_context(context: *const Context) {
    // SAFETY: the caller's contract.
    unsafe { <kernel_hal::HAL as CoreController>::set_current_thread_context(context) }
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn pend_service_call() {
    <kernel_hal::HAL as CoreController>::pend_service_call()
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) fn clear_service_call() {
    <kernel_hal::HAL as CoreController>::clear_service_call()
}
