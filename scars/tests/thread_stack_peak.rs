//! `ThreadRef::stack_peak` measures the deepest use of a thread's stack.
//!
//! The worker, at the higher priority, fills a 256-byte local through
//! `black_box` and blocks. The checker then reads the worker's peak: at
//! least the local's size, and at most the stack's size less the local's.
//! A stack left unpainted reads as used up to the canary, past that bound.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::hint::black_box;
use scars::Stack;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

/// The bytes of the worker's local.
const DEPTH: usize = 256;

type WorkerF = impl ThreadFn;
static WORKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static WORKER: Thread<{ Priority::thread(2) }, WorkerF> = Thread::new("worker");

type CheckerF = impl ThreadFn;
static CHECKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CHECKER: Thread<{ Priority::thread(1) }, CheckerF> = Thread::new("checker");

/// Write `DEPTH` bytes of the calling thread's stack.
#[inline(never)]
fn fill_local() {
    let mut local = [0u8; DEPTH];
    black_box(&mut local);
}

#[scars::init]
#[define_opaque(WorkerF, CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    let worker = WORKER
        .init(WORKER_STACK.init())
        .attach(|| {
            fill_local();
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(move || {
            let peak = worker.stack_peak();
            if peak < DEPTH || peak > stack::MEDIUM - DEPTH {
                scars::println!("worker's stack peak {}", peak);
                scars_test::test_fail()
            }
            scars_test::test_succeed()
        })
        .start();
}
