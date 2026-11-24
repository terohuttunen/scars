//! Linking a local storage entry for a type the storage holds an entry of
//! raises `LocalStorageDuplicate`. `init` links one `Tag` cell into the
//! idle thread's storage and a second one with the fault hook installed:
//! the expected fault ends the test successfully, and returning from the
//! second link fails it.
#![no_std]
#![no_main]

use scars::fault::RuntimeError;
use scars::local::{ConstLocalCell, LocalStorage};
use scars::set_fault_hook;

struct Tag(#[allow(dead_code)] u32);

static FIRST: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(1));
static SECOND: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(2));

#[scars::init]
fn init() {
    LocalStorage::put_take(&FIRST);

    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::LOCAL_STORAGE_DUPLICATE));
    // The storage holds a `Tag`: must raise LocalStorageDuplicate.
    LocalStorage::put_take(&SECOND);
    scars_test::test_fail()
}
