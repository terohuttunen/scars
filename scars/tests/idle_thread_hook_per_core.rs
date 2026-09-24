//! Each core's idle thread runs the hook defined for that core: the bare
//! attribute's on the default core, `core = 1`'s on core 1. Each hook
//! records the core it ran on, and the checker requires both to have run,
//! each on its own core.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU8, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;

const STACK_SIZE: usize = 1024;
const CHECKER_PRIORITY: Priority = Priority::thread(1);

/// Distinct from any real core index, so "never ran" is not mistaken
/// for "ran on core 0".
const NOT_RUN: u8 = 0xFF;

/// The core the default core's hook ran on.
static DEFAULT_HOOK_CORE: AtomicU8 = AtomicU8::new(NOT_RUN);
/// The core core 1's hook ran on.
static CORE1_HOOK_CORE: AtomicU8 = AtomicU8::new(NOT_RUN);

#[scars::idle_thread_hook]
fn idle_default_core() {
    DEFAULT_HOOK_CORE.store(CoreId::current().as_u8(), Ordering::SeqCst);
}

#[scars::idle_thread_hook(core = 1)]
fn idle_core1() {
    CORE1_HOOK_CORE.store(CoreId::current().as_u8(), Ordering::SeqCst);
}

type CheckerF = impl ThreadFn;

static CHECKER_STACK: Stack<STACK_SIZE> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(CheckerF)]
fn init() {
    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            // The default core idles while this thread sleeps.
            for _ in 0..100 {
                let default_core = DEFAULT_HOOK_CORE.load(Ordering::SeqCst);
                let core1 = CORE1_HOOK_CORE.load(Ordering::SeqCst);
                if default_core != NOT_RUN && core1 != NOT_RUN {
                    assert_eq!(default_core, CoreId::DEFAULT.as_u8());
                    assert_eq!(core1, 1);
                    scars_test::test_succeed();
                }
                scars::delay(Duration::from_millis(10));
            }
            scars_test::test_fail()
        })
        .start();
}
