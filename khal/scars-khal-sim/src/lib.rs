#![feature(linkage)]
extern crate libc;
extern crate std;

use core::cell::UnsafeCell;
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

pub use ::defmt::println;

pub use context::{VirtualContext, VirtualTrap};
pub use error::{SimContext, SimulatorErrorKind};
pub use interrupt::{
    InterruptClaim as SimInterruptClaim, MAX_INTERRUPT, MAX_INTERRUPT_PRIORITY,
    VirtualInterruptController, pend_interrupt,
};
pub use timer::{TIMER_FREQ_HZ, VirtualTimer};

pub type HAL = Simulator;

/// The khal's instance: written in place by `Simulator::init`, read
/// through `Simulator::instance`.
struct Instance(UnsafeCell<MaybeUninit<Simulator>>);

// SAFETY: the write through `as_uninit` happens once, before any `get`;
// every later access is through the shared reference `get` returns.
unsafe impl Sync for Instance where Simulator: Sync {}

impl Instance {
    const fn new() -> Instance {
        Instance(UnsafeCell::new(MaybeUninit::uninit()))
    }

    /// The instance's storage, for its write in place.
    ///
    /// # Safety
    /// Called once, before any `get`.
    unsafe fn as_uninit(&self) -> *mut Simulator {
        self.0.get().cast()
    }

    /// The instance.
    ///
    /// # Safety
    /// Called after the write through `as_uninit`.
    unsafe fn get(&self) -> &Simulator {
        // SAFETY: the caller's contract: the instance is written, and
        // nothing writes it again.
        unsafe { (*self.0.get()).assume_init_ref() }
    }
}

static HAL: Instance = Instance::new();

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
}

impl Simulator {
    /// The khal's instance. Any context once `init` has written it.
    fn instance() -> &'static Self {
        // SAFETY: `init` writes the instance ahead of `start_kernel`, and
        // so before any context that calls this runs.
        unsafe { HAL.get() }
    }

    /// Bring up the hardware the kernel takes and write the khal's
    /// instance.
    ///
    /// # Safety
    /// Called once, by the entry point of the default core, before any
    /// call of `instance` and ahead of `start_kernel`.
    unsafe fn init() {
        // Written field by field in place: the timer's thread takes the
        // timer's address.
        // SAFETY: the caller's contract: `init` runs once, before any
        // call of `instance`, so no reference to the instance exists.
        unsafe {
            let hal = HAL.as_uninit();
            VirtualTimer::init(&raw mut (*hal).timer);
            (*hal).interrupt_controller = VirtualInterruptController::new();
            (*hal).service_call_pending = AtomicBool::new(false);
            (*hal).service_call_deferred = AtomicBool::new(false);
            (*hal).alarm_deferred = AtomicBool::new(false);
        }
    }
}

/// Routes a panic to the kernel's fault path as a `Panic` at its location,
/// after the default hook prints its message.
fn route_panics() {
    let print = std::panic::take_hook();
    std::panic::set_hook(std::boxed::Box::new(move |info| {
        print(info);
        scars_fault::handle_panic(info.location())
    }));
}

#[unsafe(no_mangle)]
fn main() {
    route_panics();
    // SAFETY: the default core's entry point runs once, and `init`
    // brings up the hardware ahead of `start_kernel`.
    unsafe {
        Simulator::init();
        Simulator::start_kernel();
    }
}

scars_khal::idle_thread_hooks!(Simulator; 0);
