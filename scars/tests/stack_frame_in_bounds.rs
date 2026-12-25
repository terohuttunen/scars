//! Attaching a thread to the smallest stack `Stack::new` accepts writes
//! nothing outside the stack's usable part: the canary, where the khal
//! keeps one, stays intact, and so does a guard array directly below the
//! stack in one `repr(C)` static. A khal that refuses the stack faults in
//! `attach`, which ends the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars_khal::CoreController;

type Hal = scars::khal::HAL;

/// The khal's stack alignment, the unit of the usable stack's size.
const ALIGN: usize = core::mem::align_of::<<Hal as CoreController>::StackMemory<0>>();

/// The span `Stack::init` splits off the front of the allocation: the
/// khal's guard, or on a stack the khal does not check a canary of 16
/// bytes or one alignment unit where that is larger.
const RESERVED_SIZE: usize = match <Hal as CoreController>::STACK_GUARD_SIZE {
    Some(size) => size,
    None if ALIGN > 16 => ALIGN,
    None => 16,
};
const MIN_SIZE: usize =
    RESERVED_SIZE + <Hal as CoreController>::MIN_STACK_SIZE.next_multiple_of(ALIGN);

const GUARD: u32 = 0xA5A5_A5A5;
const GUARD_WORDS: usize = 8;

#[repr(C)]
struct Guarded {
    guard: [AtomicU32; GUARD_WORDS],
    stack: Stack<MIN_SIZE>,
}

static GUARDED: Guarded = Guarded {
    guard: [const { AtomicU32::new(GUARD) }; GUARD_WORDS],
    stack: Stack::new(),
};

type SmallF = impl ThreadFn;

static SMALL: Thread<{ Priority::thread(1) }, SmallF> = Thread::new("small");

#[scars::init]
#[define_opaque(SmallF)]
fn init() {
    // The sim refuses a stack below the host's thread stack minimum.
    #[cfg(feature = "khal-sim")]
    set_fault_hook(|info| {
        scars_test::expect_fault(
            info,
            scars::khal::SimulatorErrorKind::THREAD_STACK_INIT_FAILED,
        )
    });
    #[cfg(not(feature = "khal-sim"))]
    set_fault_hook(|_| scars_test::test_succeed());

    let small = SMALL.init(GUARDED.stack.init()).attach(|| loop {});

    if !small.stack_ref().is_alive() {
        scars::println!("canary of a {}-byte stack overwritten", MIN_SIZE);
        scars_test::test_fail();
    }
    for (i, word) in GUARDED.guard.iter().enumerate() {
        let value = word.load(Ordering::SeqCst);
        if value != GUARD {
            scars::println!("guard word {} overwritten: {:#010x}", i, value);
            scars_test::test_fail();
        }
    }
    scars_test::test_succeed()
}
