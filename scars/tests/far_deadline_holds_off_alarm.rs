//! A deadline whose high clock word has bit 31 set holds off the
//! kernel alarm while the clock is below it: the STM32F4 alarm
//! interrupt compares the high words unsigned, so a low-word match
//! below the deadline returns ahead of the kernel.
//!
//! - The sleeper delays until a deadline with bit 63 set whose low word
//!   is 50 ms ahead, the one kernel timer armed.
//! - The `isr_enter` trace hook counts the kernel's interrupt entries
//!   from the delay on.
//! - The idle thread's hook ends the run 300 ms after the delay began,
//!   and checks that the count is zero.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::ThreadRef;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

/// Kernel interrupt entries since `ARMED`.
static ENTERS: AtomicU32 = AtomicU32::new(0);
/// The tick the sleeper's delay began at.
static START: AtomicU64 = AtomicU64::new(0);
/// Set by the sleeper ahead of its delay, with `START` written.
static ARMED: AtomicBool = AtomicBool::new(false);

#[scars::trace_isr_enter]
fn isr_enter() {
    if ARMED.load(Ordering::SeqCst) {
        ENTERS.fetch_add(1, Ordering::SeqCst);
    }
}

#[scars::trace_isr_exit]
fn isr_exit() {}

#[scars::trace_isr_exit_to_scheduler]
fn isr_exit_to_scheduler() {}

#[scars::trace_thread_new]
fn thread_new(_thread: ThreadRef) {}

#[scars::trace_thread_exec_begin]
fn thread_exec_begin(_thread: ThreadRef) {}

#[scars::trace_thread_exec_end]
fn thread_exec_end(_thread: ThreadRef) {}

#[scars::trace_thread_ready_begin]
fn thread_ready_begin(_thread: ThreadRef) {}

#[scars::trace_thread_ready_end]
fn thread_ready_end(_thread: ThreadRef) {}

#[scars::trace_system_idle]
fn system_idle() {}

#[scars::idle_thread_hook]
fn idle() {
    if !ARMED.load(Ordering::SeqCst) {
        return;
    }
    let start = Instant::from_ticks(START.load(Ordering::SeqCst));
    if Instant::now() < start + Duration::from_millis(300) {
        return;
    }
    let enters = ENTERS.load(Ordering::SeqCst);
    if enters != 0 {
        scars::printkln!("kernel interrupt entries before the deadline: {}", enters);
        scars_test::test_fail();
    }
    scars_test::test_succeed()
}

type SleeperF = impl ThreadFn;

static SLEEPER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static SLEEPER: Thread<{ Priority::thread(1) }, SleeperF> = Thread::new("sleeper");

#[scars::init]
#[define_opaque(SleeperF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    SLEEPER
        .init(SLEEPER_STACK.init())
        .attach(|| {
            let now = Instant::now();
            START.store(now.as_ticks(), Ordering::SeqCst);
            let low = (now + Duration::from_millis(50)).as_ticks() & 0xffff_ffff;
            ARMED.store(true, Ordering::SeqCst);
            scars::delay_until(Instant::from_ticks(1 << 63 | low));
            scars_test::test_fail()
        })
        .start();
}
