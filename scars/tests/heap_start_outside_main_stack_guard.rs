//! A heap at cortex-m-rt's `__sheap` (`cortex_m_rt::heap_start()`)
//! lies outside the main stack's MPU guard: a thread writes and reads
//! back `HEAP_SIZE` bytes from `__sheap` up, which with the guard less
//! than `HEAP_SIZE` bytes above `__sheap` reach it. A khal without an
//! MPU guard of the main stack skips the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

/// The bytes the thread writes from `__sheap` up: the guard's 256 bytes
/// and the 252 at most that align its base to 256.
const HEAP_SIZE: usize = 512;

type HeapUserF = impl ThreadFn;
static HEAP_USER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static HEAP_USER: Thread<{ Priority::thread(1) }, HeapUserF> = Thread::new("heap_user");

/// Whether the khal guards the main stack with an MPU region.
const CHECKED: bool = cfg!(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840"
));

/// cortex-m-rt's heap start, 4-byte aligned.
#[cfg(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840"
))]
fn heap_start() -> *mut u32 {
    unsafe extern "C" {
        static mut __sheap: u32;
    }
    &raw mut __sheap
}

#[cfg(not(any(
    feature = "khal-stm32f4",
    feature = "khal-stm32h7",
    feature = "khal-nrf52840"
)))]
fn heap_start() -> *mut u32 {
    core::ptr::null_mut()
}

#[scars::init]
#[define_opaque(HeapUserF)]
fn init() {
    if !CHECKED {
        scars::println!("the khal has no MPU guard of the main stack");
        scars_test::test_succeed();
    }
    set_fault_hook(|_| scars_test::test_fail());

    let _ = HEAP_USER
        .init(HEAP_USER_STACK.init())
        .attach(|| {
            let heap = heap_start();
            let words = HEAP_SIZE / size_of::<u32>();
            for i in 0..words {
                // SAFETY: cortex-m-rt reserves the RAM from `__sheap` up
                // for the heap, which no other code of the test uses.
                unsafe { heap.add(i).write_volatile(i as u32) };
            }
            for i in 0..words {
                // SAFETY: as the writes.
                let word = unsafe { heap.add(i).read_volatile() };
                if word != i as u32 {
                    scars::println!("the heap's word {} reads {}", i, word);
                    scars_test::test_fail();
                }
            }
            scars_test::test_succeed()
        })
        .start();
}
