//! With `tracing`, a thread inside a section of an interrupt-ceiling lock
//! holds off the kernel alarm, the lowest interrupt priority: the
//! interrupt trace hooks report no entry while the section is open.
//!
//! - `sleeper` (2) delays 5 ms; the alarm that ends the delay falls due
//!   during the section.
//! - `spinner` (1) spins inside a section of `DATA`'s lock until 20 ms,
//!   then delays, and checks the entries counted inside the section.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::sync::{CeilingLock, Protected};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars::{Stack, ThreadRef};
use scars_test::stack;

static DATA: Protected<u32, CeilingLock<{ Priority::interrupt(1) }>> = Protected::new(0);
/// Set while `spinner`'s section of `DATA`'s lock is open.
static IN_SECTION: AtomicBool = AtomicBool::new(false);
/// Interrupt entries traced while `IN_SECTION` was set.
static ENTERS_IN_SECTION: AtomicU32 = AtomicU32::new(0);

#[scars::trace_isr_enter]
fn isr_enter() {
    if IN_SECTION.load(Ordering::SeqCst) {
        ENTERS_IN_SECTION.fetch_add(1, Ordering::SeqCst);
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

type SleeperF = impl ThreadFn;
type SpinnerF = impl ThreadFn;
static SLEEPER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static SPINNER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static SLEEPER: Thread<{ Priority::thread(2) }, SleeperF> = Thread::new("sleeper");
static SPINNER: Thread<{ Priority::thread(1) }, SpinnerF> = Thread::new("spinner");

#[scars::init]
#[define_opaque(SleeperF, SpinnerF)]
fn init() {
    SLEEPER
        .init(SLEEPER_STACK.init())
        .attach(|| {
            scars::delay(Duration::from_millis(5));
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();
    SPINNER
        .init(SPINNER_STACK.init())
        .attach(|| {
            let start = Instant::now();
            DATA.with(|_, _| {
                IN_SECTION.store(true, Ordering::SeqCst);
                while Instant::now() < start + Duration::from_millis(20) {}
                IN_SECTION.store(false, Ordering::SeqCst);
            });
            scars::delay(Duration::from_millis(5));
            let entries = ENTERS_IN_SECTION.load(Ordering::SeqCst);
            if entries != 0 {
                scars::printkln!("{} interrupt entries inside the section", entries);
                scars_test::test_fail();
            }
            scars_test::test_succeed()
        })
        .start();
}
