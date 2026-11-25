//! With `track-locks`, the fault report names the call that locked the
//! priority inheritance mutex the faulting thread holds.
//!
//! The holder, at priority 3, locks a `Mutex`, enters a barrier of a
//! `Protected` under a preempt lock, and raises `TimeOverflow` in the
//! barrier's closure. The fault hook checks that the report lists the
//! barrier's preempt lock section and the mutex, each at its line of this
//! file.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::{LockKind, RuntimeError};
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{Mutex, PreemptLock, Protected};
use scars::thread::{Thread, ThreadFn};
use scars::{runtime_error, set_fault_hook};
use scars_test::stack;

static MUTEX: Mutex<u32> = Mutex::new(0);
static PROTECTED: Protected<u32, PreemptLock> = Protected::new(0);

/// The lines of the barrier and the mutex acquisitions.
static LINES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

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
        // The kind and whether the entry has an address.
        let expected = [(LockKind::Preempt, false), (LockKind::Inheritance, true)];
        let mut count = 0;
        report.kernel.held_locks(&mut |lock| {
            if count >= expected.len() {
                check(false, "extra lock");
            }
            let (kind, addressed) = expected[count];
            check(lock.kind == kind, "kind");
            check(lock.address.is_some() == addressed, "address");
            check(lock.ceiling.is_none(), "ceiling");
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
            LINES[1].store(line!() + 1, Ordering::SeqCst);
            let _guard = MUTEX.lock();
            LINES[0].store(line!() + 1, Ordering::SeqCst);
            let () = PROTECTED.with_barrier(|_, _| runtime_error!(RuntimeError::TimeOverflow));
            scars_test::test_fail()
        })
        .start();
}
