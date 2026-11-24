#![cfg_attr(not(feature = "std"), no_std)]
#[allow(unused_imports)]
use core::panic::PanicInfo;
use scars_fault::FaultCode;
use scars_khal::{CoreController, FaultReport};

#[cfg(not(any(feature = "std", feature = "semihosting", feature = "rtt")))]
compile_error!(
    "scars-test requires one of the output backend features: `std`, `semihosting`, or `rtt`"
);

#[cfg(feature = "semihosting")]
use semihosting::{print, println};

#[cfg(feature = "rtt")]
use defmt::println as print;
#[cfg(feature = "rtt")]
use defmt::println;
#[cfg(feature = "rtt")]
use defmt_rtt as _;

unsafe extern "Rust" {
    unsafe fn exit_scars(exit_code: i32) -> !;
}

pub trait ScarsTest {
    fn run(&self);

    fn name(&self) -> &'static str;
}

impl<T> ScarsTest for T
where
    T: Fn(),
{
    fn run(&self) {
        print!("{}...\t", self.name());
        self();
        println!("[ok]");
    }

    fn name(&self) -> &'static str {
        core::any::type_name::<T>()
    }
}

pub fn test_runner(tests: &[&dyn ScarsTest]) -> ! {
    println!("Running {} tests", tests.len());
    for test in tests {
        test.run();
    }

    unsafe { exit_scars(0) }
}

pub fn test_succeed() -> ! {
    println!("[ok]");
    unsafe { exit_scars(0) }
}

pub fn test_fail() -> ! {
    println!("[failed]");
    unsafe { exit_scars(1) }
}

/// Ends the test from a fault hook: passes when `report` carries the code
/// `expected`, and fails otherwise, printing the code `report` carries
/// and where it was raised.
pub fn expect_fault<H: CoreController>(report: &FaultReport<'_, H>, expected: FaultCode) -> ! {
    let raised = report.error.code();
    if raised == expected {
        test_succeed()
    }
    println!(
        "expected fault {}.{}, raised {}.{}",
        expected.domain(),
        expected.number(),
        raised.domain(),
        raised.number()
    );
    if let Some(location) = report.location {
        println!("at {}:{}", location.file(), location.line());
    }
    test_fail()
}

pub mod stack {
    //! Thread stack sizes for tests, in bytes, in three tiers,
    //! `SMALL <= MEDIUM <= LARGE`. A test gives each thread the smallest
    //! tier it runs in on every board. A board sets each tier's size
    //! through `SCARS_TEST_STACK_SMALL`, `SCARS_TEST_STACK_MEDIUM` and
    //! `SCARS_TEST_STACK_LARGE` in its manifest's `[env]`. Unset, every
    //! tier is 16384 bytes on a hosted target, and a bare-metal target's
    //! tiers are 1024, 2048 and 4096 bytes.

    mod sizes {
        include!(concat!(env!("OUT_DIR"), "/stack_sizes.rs"));
    }

    /// A thread that calls kernel services and assertions from its own
    /// body.
    pub const SMALL: usize = sizes::SMALL;

    /// A thread that runs an executor or formats output, or otherwise
    /// needs more than `SMALL`.
    pub const MEDIUM: usize = sizes::MEDIUM;

    /// A thread that needs more than `MEDIUM`.
    pub const LARGE: usize = sizes::LARGE;
}
