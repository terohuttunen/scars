//! With `track-locks`, the fault report names every lock the faulting
//! thread holds, with the call that took it.
//!
//! The holder, at priority 3, takes and drops an interrupt lock guard,
//! then enters a nesting ceiling section at ceiling 6, a preempt lock
//! section, a spin lock guard and an interrupt lock section, and raises
//! `TimeOverflow` there. The fault hook checks that the report lists the
//! four in that order, each at its line of this file, the guard it
//! dropped not among them.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::{LockKind, PriorityInfo, RuntimeError};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{CeilingLock, InterruptLock, PreemptLock, SpinLock};
use scars::thread::{Thread, ThreadFn};
use scars_test::stack;

static SPIN: SpinLock = SpinLock::new();
static GUARDED: InterruptLock = InterruptLock::new();

/// The lines of the nesting, preempt, spin and interrupt acquisitions.
static LINES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

type HolderF = impl ThreadFn;
static HOLDER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static HOLDER: Thread<{ Priority::thread(3) }, HolderF> = Thread::new("holder");

fn check(condition: bool, what: &str) {
    if !condition {
        scars::println!("held locks: {}", what);
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(HolderF)]
fn init() {
    set_fault_hook(|report| {
        if report.error.code() != RuntimeError::TIME_OVERFLOW {
            scars_test::expect_fault(report, RuntimeError::TIME_OVERFLOW)
        }
        let expected = [
            (LockKind::Nesting, None, Some(PriorityInfo::Thread(6))),
            (LockKind::Preempt, None, None),
            (LockKind::Spin, Some(&SPIN as *const _ as usize), None),
            (LockKind::Interrupt, None, None),
        ];
        let mut count = 0;
        report.kernel.held_locks(&mut |lock| {
            if count >= expected.len() {
                check(false, "extra lock");
            }
            let (kind, address, ceiling) = expected[count];
            check(lock.kind == kind, "kind");
            check(lock.address == address, "address");
            check(lock.ceiling == ceiling, "ceiling");
            match lock.location {
                Some(location) => {
                    check(location.file() == file!(), "file");
                    check(
                        location.line() == LINES[count].load(Ordering::SeqCst),
                        "line",
                    );
                }
                None => check(false, "location"),
            }
            count += 1;
        });
        check(count == expected.len(), "lock count");
        scars_test::test_succeed()
    });

    HOLDER
        .init(HOLDER_STACK.init())
        .attach(|| {
            drop(GUARDED.lock());
            LINES[0].store(line!() + 1, Ordering::SeqCst);
            CeilingLock::<{ Priority::thread(6) }>::with(|_| {
                LINES[1].store(line!() + 1, Ordering::SeqCst);
                <PreemptLock>::with(|_| {
                    LINES[2].store(line!() + 1, Ordering::SeqCst);
                    let _spin = SPIN.lock();
                    LINES[3].store(line!() + 1, Ordering::SeqCst);
                    <InterruptLock>::with(|_| {
                        scars::runtime_error!(RuntimeError::TimeOverflow);
                    });
                });
            });
            scars_test::test_fail()
        })
        .start();
}
