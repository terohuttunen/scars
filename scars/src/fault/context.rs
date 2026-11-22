//! The running-context frames `dispatch_fault` prepends to a
//! [`FaultInfo`](super::FaultInfo) ahead of the khal's
//! `CoreController::on_fault`: [`ThreadContext`] for a thread,
//! [`InterruptContext`] for an interrupt handler and [`BootstrapContext`]
//! before the scheduler runs.
//!
//! `dispatch_fault` fills their fields with plain loads, under no preempt
//! lock.

use crate::priority::Priority;
use crate::thread::ThreadExecutionState;
use scars_fault::FaultContext;

/// Snapshot of the running thread at fault time.
#[derive(FaultContext)]
#[fault(
    "thread '{name}' (id {thread_id}, base priority {base_priority}, active {active_priority}, state {state:?})"
)]
pub struct ThreadContext {
    pub thread_id: u32,
    pub name: &'static str,
    pub base_priority: Priority,
    pub active_priority: Priority,
    pub state: ThreadExecutionState,
}

/// Snapshot of the running interrupt handler at fault time.
#[derive(FaultContext)]
#[fault("interrupt #{irq_number} (base priority {base_priority}, active {active_priority})")]
pub struct InterruptContext {
    pub irq_number: u16,
    pub base_priority: Priority,
    pub active_priority: Priority,
}

/// Marker context for faults raised before the scheduler is running.
#[derive(FaultContext)]
#[fault("during early init (scheduler not running)")]
pub struct BootstrapContext;
