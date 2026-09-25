//! Threads on two cores print at the same time. The log output is
//! shared by the cores, so each print excludes the other core's.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const PRIORITY: Priority = Priority::thread(2);
const LINES: u32 = 2_000;

static DONE: AtomicU32 = AtomicU32::new(0);

type PrinterF = impl ThreadFn;
type Printer1F = impl ThreadFn;

static STACK0: Stack<{ stack::MEDIUM }> = Stack::new();
static PRINTER0: Thread<PRIORITY, PrinterF, { CoreId::DEFAULT }> = Thread::new("printer0");
static STACK1: Stack<{ stack::MEDIUM }> = Stack::new();
static PRINTER1: Thread<PRIORITY, Printer1F, { CoreId::new(1) }> = Thread::new("printer1");

fn print_lines() {
    for line in 0..LINES {
        scars::printkln!("core {} line {}", CoreId::current().as_u8(), line);
    }
    DONE.fetch_add(1, Ordering::SeqCst);
}

#[scars::init]
#[define_opaque(PrinterF, Printer1F)]
fn init() {
    PRINTER1
        .init(STACK1.init())
        .attach(|| {
            print_lines();
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();

    PRINTER0
        .init(STACK0.init())
        .attach(|| {
            print_lines();
            while DONE.load(Ordering::SeqCst) < 2 {
                scars::delay(Duration::from_millis(10));
            }
            scars_test::test_succeed()
        })
        .start();
}
