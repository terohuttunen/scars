//! A context switch leaves `MPU_RNR` as the switched-out thread set it:
//! a thread that selects an MPU region, blocks and resumes programs the
//! region it selected. The thread selects region 0, delays, and reads
//! `MPU_RNR` back. A khal without an MPU guard of thread stacks skips the
//! test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

/// The region the thread selects, below the khal's guard regions.
const REGION: u32 = 0;

type SelectorF = impl ThreadFn;
static SELECTOR_STACK: Stack<{ stack::SMALL }> = Stack::new();
static SELECTOR: Thread<{ Priority::thread(1) }, SelectorF> = Thread::new("selector");

/// Whether the khal guards thread stacks with an MPU region.
const CHECKED: bool = cfg!(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840"
));

/// `MPU_RNR`, the region number register of ARMv7-M.
const MPU_RNR: usize = 0xE000_ED98;

fn read_rnr() -> u32 {
    // SAFETY: a register of the System Control Space on every ARMv7-M
    // core; `CHECKED` khals alone call this.
    unsafe { core::ptr::read_volatile(MPU_RNR as *const u32) }
}

fn write_rnr(region: u32) {
    // SAFETY: as `read_rnr`; the write selects a region and changes no
    // region's attributes.
    unsafe { core::ptr::write_volatile(MPU_RNR as *mut u32, region) };
}

#[scars::init]
#[define_opaque(SelectorF)]
fn init() {
    if !CHECKED {
        scars::println!("the khal has no MPU guard of thread stacks");
        scars_test::test_succeed();
    }
    set_fault_hook(|_| scars_test::test_fail());

    let _ = SELECTOR
        .init(SELECTOR_STACK.init())
        .attach(|| {
            write_rnr(REGION);
            scars::delay(Duration::from_millis(10));
            let region = read_rnr();
            if region != REGION {
                scars::println!(
                    "the context switch moved MPU_RNR from {} to {}",
                    REGION,
                    region
                );
                scars_test::test_fail();
            }
            scars_test::test_succeed()
        })
        .start();
}
