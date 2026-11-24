//! A shared borrow of a local storage entry that is borrowed exclusively
//! raises `BorrowConflict`. `init` links a `Tag` cell into the idle
//! thread's storage, holds an exclusive borrow of it, and takes a shared
//! borrow with the fault hook installed: the expected fault ends the test
//! successfully, and returning from the shared borrow fails it.
#![no_std]
#![no_main]

use scars::fault::RuntimeError;
use scars::local::{ConstLocalCell, LocalStorage};
use scars::set_fault_hook;

struct Tag(#[allow(dead_code)] u32);

static TAG: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(1));

#[scars::init]
fn init() {
    LocalStorage::put_take(&TAG);
    let _exclusive = LocalStorage::borrow_mut::<Tag>();

    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::BORROW_CONFLICT));
    // Borrowed exclusively: must raise BorrowConflict.
    let _shared = LocalStorage::borrow::<Tag>();
    scars_test::test_fail()
}
