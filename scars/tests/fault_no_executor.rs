//! A `LocalExecutor` call from a context without an executor raises
//! `NoExecutor`. `init` runs in the idle thread, which has none.
//! Exercises the fault hook: the expected fault ends the test
//! successfully, and returning from the call fails it.
#![no_std]
#![no_main]

use scars::fault::RuntimeError;
use scars::local::LocalExecutor;
use scars::set_fault_hook;

#[scars::init]
fn init() {
    if LocalExecutor::is_available() {
        scars_test::test_fail()
    }

    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::NO_EXECUTOR));
    // No executor in the idle thread: must raise NoExecutor.
    let _ = LocalExecutor::priority();
    scars_test::test_fail()
}
