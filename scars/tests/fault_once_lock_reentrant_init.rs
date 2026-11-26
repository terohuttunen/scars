//! A `OnceLock` initialization that calls `get_or_init` on its own cell
//! raises `LockAlreadyHeld`: the running `init` returns into the cell, so
//! the nested call finds the initialization in progress. The expected
//! fault ends the test successfully, and `get_or_init` returning fails it.
#![no_std]
#![no_main]

use scars::fault::RuntimeError;
use scars::set_fault_hook;
use scars::sync::OnceLock;

static ONCE: OnceLock<u32> = OnceLock::new();

#[scars::init]
fn init() {
    set_fault_hook(|report| scars_test::expect_fault(report, RuntimeError::LOCK_ALREADY_HELD));
    ONCE.get_or_init(|| *ONCE.get_or_init(|| 1) + 1);
    scars_test::test_fail()
}
