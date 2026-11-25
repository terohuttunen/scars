//! With `track-locks`, the fault report names the call into each mutex
//! or primitive that took a lock the faulting thread holds, and a lock a
//! condvar wait takes again keeps the call that took it.
//!
//! The holder, at priority 3, locks a ceiling mutex at ceiling 5 and
//! waits on a condvar with its guard, which a notifier at priority 2
//! wakes. Holding the mutex again, it enters a `Protected` under a
//! nesting ceiling lock at ceiling 6, the initialization of a `OnceLock`
//! under an interrupt lock and an interrupt mutex, and raises
//! `TimeOverflow` there. The fault hook checks that the report lists the
//! `Protected` section, the `OnceLock` section, the interrupt mutex's
//! guard and the ceiling mutex in that order, each at its line of this
//! file.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::{LockKind, PriorityInfo, RuntimeError};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::sync::{CeilingLock, CeilingMutex, Condvar, InterruptMutex, OnceLock, Protected};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

static MUTEX: CeilingMutex<u32, { Priority::thread(5) }> = CeilingMutex::new(0);
static CONDVAR: Condvar = Condvar::new();
static PROTECTED: Protected<u32, CeilingLock<{ Priority::thread(6) }>> = Protected::new(0);
static ONCE: OnceLock<u32> = OnceLock::new();
static INTERRUPT_MUTEX: InterruptMutex<u32> = InterruptMutex::new(0);

/// The lines of the `Protected`, `OnceLock`, interrupt mutex and ceiling
/// mutex acquisitions.
static LINES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

type HolderF = impl ThreadFn;
static HOLDER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static HOLDER: Thread<{ Priority::thread(3) }, HolderF> = Thread::new("holder");

type NotifierF = impl ThreadFn;
static NOTIFIER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static NOTIFIER: Thread<{ Priority::thread(2) }, NotifierF> = Thread::new("notifier");

fn check(condition: bool, what: &str) {
    if !condition {
        scars::println!("held locks: {}", what);
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(HolderF, NotifierF)]
fn init() {
    set_fault_hook(|report| {
        if report.error.code() != RuntimeError::TIME_OVERFLOW {
            scars_test::expect_fault(report, RuntimeError::TIME_OVERFLOW)
        }
        // The kind, whether the entry has an address, and the ceiling.
        let expected = [
            (LockKind::Nesting, false, Some(PriorityInfo::Thread(6))),
            (LockKind::Interrupt, false, None),
            (LockKind::Interrupt, true, None),
            (LockKind::Ceiling, true, Some(PriorityInfo::Thread(5))),
        ];
        let mut count = 0;
        report.kernel.held_locks(&mut |lock| {
            if count >= expected.len() {
                check(false, "extra lock");
            }
            let (kind, addressed, ceiling) = expected[count];
            check(lock.kind == kind, "kind");
            check(lock.address.is_some() == addressed, "address");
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
            LINES[3].store(line!() + 1, Ordering::SeqCst);
            let guard = MUTEX.lock();
            let _guard = CONDVAR.wait(guard);
            LINES[0].store(line!() + 1, Ordering::SeqCst);
            PROTECTED.with(|_, _| {
                LINES[1].store(line!() + 1, Ordering::SeqCst);
                ONCE.get_or_init(|| {
                    LINES[2].store(line!() + 1, Ordering::SeqCst);
                    let _interrupt = INTERRUPT_MUTEX.lock();
                    scars::runtime_error!(RuntimeError::TimeOverflow)
                });
            });
            scars_test::test_fail()
        })
        .start();

    NOTIFIER
        .init(NOTIFIER_STACK.init())
        .attach(|| {
            CONDVAR.notify_one();
            loop {
                scars::delay(Duration::from_secs(1));
            }
        })
        .start();
}
