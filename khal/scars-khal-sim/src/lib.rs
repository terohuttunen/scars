#![feature(sync_unsafe_cell)]
#![feature(linkage)]
extern crate libc;
extern crate std;

use core::cell::SyncUnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::AtomicBool;
use scars_khal::*;

mod context;
mod defmt;
mod error;
mod flow;
mod interrupt;
pub mod pac;
mod signal;
mod timer;

pub use ::defmt::println as printk;
pub use ::defmt::println as printkln;

pub use context::{VirtualContext, VirtualTrap};
pub use error::{SimContext, SimulatorError, SimulatorErrorKind};
pub use interrupt::{
    InterruptClaim as SimInterruptClaim, MAX_INTERRUPT, MAX_INTERRUPT_PRIORITY,
    VirtualInterruptController, pend_interrupt,
};
pub use timer::{TIMER_FREQ_HZ, VirtualTimer};

pub type HAL = Simulator;

// Static HAL instance using SyncUnsafeCell directly
static HAL: SyncUnsafeCell<MaybeUninit<Simulator>> = SyncUnsafeCell::new(MaybeUninit::uninit());

pub struct Simulator {
    timer: VirtualTimer,
    interrupt_controller: VirtualInterruptController,
    /// A service call is pended and its signal queued, to the thread
    /// current at the pend and, when a trap switches threads before it
    /// is taken, to the thread the trap resumes. Set by
    /// `pend_service_call`, which sends one signal per setting; taken
    /// by the service-call handler.
    service_call_pending: AtomicBool,
    /// A service call pended while a critical section or the interrupt
    /// threshold of the thread masked it. Set by `pend_service_call` from
    /// thread context, and by `defer_service_call` for a service-call
    /// trap the interrupted thread masks; taken by
    /// `deliver_deferred_service_call` from `release_local_lock` and
    /// `set_interrupt_threshold` once nothing masks it. Clear whenever
    /// `service_call_pending` is.
    service_call_deferred: AtomicBool,
    /// A kernel alarm delivered while the thread's interrupt threshold
    /// masked it. Set by `VirtualTimer::handle_alarm`; taken by
    /// `VirtualTimer::deliver_deferred_alarm` from
    /// `set_interrupt_threshold` once the threshold unmasks it.
    alarm_deferred: AtomicBool,
}

unsafe impl Sync for Simulator {}

impl HardwareAbstractionLayer for Simulator {
    const NAME: &'static str = "Simulator";

    fn instance() -> &'static Self {
        unsafe { (&*HAL.get()).assume_init_ref() }
    }

    unsafe fn init(hal: *mut Self) {
        unsafe {
            VirtualTimer::init(&raw mut (*hal).timer);
            (*hal).interrupt_controller = VirtualInterruptController::new();
            (*hal).service_call_pending = AtomicBool::new(false);
            (*hal).service_call_deferred = AtomicBool::new(false);
            (*hal).alarm_deferred = AtomicBool::new(false);
        }
    }
}

#[unsafe(no_mangle)]
fn main() {
    unsafe {
        start_kernel();
    }
}

scars_khal::idle_thread_hooks!(Simulator; 0);
