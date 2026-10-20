//! With `tracing`, the thread trace hooks report a thread ready from its
//! wake until it blocks, ahead of the switch away from it, and executing
//! between its exec begin and end. A switch to the idle thread reports
//! idle and no thread, and a thread switched away from while running
//! stays ready, unreported.
//!
//! - `high` (2) waits for `GO`, which `low` (1) sends once it records
//!   the hooks; `high` preempts `low`, sets `RAN`, and delays for a
//!   second.
//! - `low` spins until `RAN` and delays, which leaves the core idle
//!   until it wakes; then it checks the record.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars::{Events, Stack, ThreadRef, WaitEvents};
use scars_test::stack;

/// Sent by `low` to wake `high` once the hooks are recorded.
const GO: Events = 1 << 0;

const READY_BEGIN: u32 = 10;
const READY_END: u32 = 20;
const EXEC_BEGIN: u32 = 30;
const EXEC_END: u32 = 40;
const IDLE: u32 = 50;

/// Hook codes: the hook plus the thread, `LOW` or `HIGH`; `OTHER` for
/// any other thread.
const LOW: u32 = 1;
const HIGH: u32 = 2;
const OTHER: u32 = 9;

const EXPECTED: [u32; 11] = [
    READY_BEGIN + HIGH,
    EXEC_END + LOW,
    EXEC_BEGIN + HIGH,
    READY_END + HIGH,
    EXEC_END + HIGH,
    EXEC_BEGIN + LOW,
    READY_END + LOW,
    EXEC_END + LOW,
    IDLE,
    READY_BEGIN + LOW,
    EXEC_BEGIN + LOW,
];

const CAPACITY: usize = 32;
static RECORD: [AtomicU32; CAPACITY] = [const { AtomicU32::new(0) }; CAPACITY];
static RECORDED: AtomicU32 = AtomicU32::new(0);
static RECORDING: AtomicBool = AtomicBool::new(false);
/// Set by `high` after its wake.
static RAN: AtomicBool = AtomicBool::new(false);

fn thread_code(thread: ThreadRef) -> u32 {
    match thread.name() {
        "low" => LOW,
        "high" => HIGH,
        _ => OTHER,
    }
}

fn record(code: u32) {
    if RECORDING.load(Ordering::SeqCst) {
        let i = RECORDED.fetch_add(1, Ordering::SeqCst) as usize;
        if i < CAPACITY {
            RECORD[i].store(code, Ordering::SeqCst);
        }
    }
}

#[scars::trace_thread_new]
fn thread_new(_thread: ThreadRef) {}

#[scars::trace_thread_ready_begin]
fn thread_ready_begin(thread: ThreadRef) {
    record(READY_BEGIN + thread_code(thread));
}

#[scars::trace_thread_ready_end]
fn thread_ready_end(thread: ThreadRef) {
    record(READY_END + thread_code(thread));
}

#[scars::trace_thread_exec_begin]
fn thread_exec_begin(thread: ThreadRef) {
    record(EXEC_BEGIN + thread_code(thread));
}

#[scars::trace_thread_exec_end]
fn thread_exec_end(thread: ThreadRef) {
    record(EXEC_END + thread_code(thread));
}

#[scars::trace_system_idle]
fn system_idle() {
    record(IDLE);
}

#[scars::trace_isr_enter]
fn isr_enter() {}

#[scars::trace_isr_exit]
fn isr_exit() {}

#[scars::trace_isr_exit_to_scheduler]
fn isr_exit_to_scheduler() {}

type LowF = impl ThreadFn;
type HighF = impl ThreadFn;

static LOW_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static LOW_THREAD: Thread<{ Priority::thread(1) }, LowF> = Thread::new("low");
static HIGH_STACK: Stack<{ stack::SMALL }> = Stack::new();
static HIGH_THREAD: Thread<{ Priority::thread(2) }, HighF> = Thread::new("high");

#[scars::init]
#[define_opaque(LowF, HighF)]
fn init() {
    let high = HIGH_THREAD
        .init(HIGH_STACK.init())
        .attach(|| {
            WaitEvents::with_events(GO).wait();
            RAN.store(true, Ordering::SeqCst);
            scars::delay(Duration::from_secs(1));
            scars_test::test_fail()
        })
        .start();

    LOW_THREAD
        .init(LOW_STACK.init())
        .attach(move || {
            RECORDING.store(true, Ordering::SeqCst);
            high.send_events(GO);
            while !RAN.load(Ordering::SeqCst) {}
            scars::delay(Duration::from_millis(5));
            RECORDING.store(false, Ordering::SeqCst);

            let recorded = (RECORDED.load(Ordering::SeqCst) as usize).min(CAPACITY);
            let matches = recorded == EXPECTED.len()
                && (0..recorded).all(|i| RECORD[i].load(Ordering::SeqCst) == EXPECTED[i]);
            if !matches {
                for i in 0..recorded {
                    scars::printkln!("{}: {}", i, RECORD[i].load(Ordering::SeqCst));
                }
                scars_test::test_fail();
            }
            scars_test::test_succeed()
        })
        .start();
}
