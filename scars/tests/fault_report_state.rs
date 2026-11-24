//! The fault report reads the kernel's state on the faulting core: the
//! faulting thread, the locks it holds, the core's threads and its masking
//! state.
//!
//! - The sleeper, at priority 2, blocks in a delay.
//! - The holder, at priority 3, takes a scoped ceiling lock at ceiling 5,
//!   enters a nesting ceiling section at ceiling 6 and raises
//!   `TimeOverflow` there.
//! - The fault hook checks the report: the holder runs at priority 6 and
//!   holds the nesting section and the scoped lock, the sleeper is
//!   blocked, the idle thread is listed, and no interrupt lock or preempt
//!   lock is held.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::pin::Pin;
use scars::Stack;
use scars::fault::{FaultContext, LockKind, PriorityInfo, RuntimeError, ThreadState};
use scars::prelude::*;
use scars::set_fault_hook;
use scars::sync::CeilingLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const SCOPED_CEILING: Priority = Priority::thread(5);
const NESTING_CEILING: Priority = Priority::thread(6);

static SCOPED: CeilingLock<SCOPED_CEILING> = CeilingLock::new();

type SleeperF = impl ThreadFn;
static SLEEPER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static SLEEPER: Thread<{ Priority::thread(2) }, SleeperF> = Thread::new("sleeper");

type HolderF = impl ThreadFn;
static HOLDER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static HOLDER: Thread<{ Priority::thread(3) }, HolderF> = Thread::new("holder");

fn check(condition: bool, what: &str) {
    if !condition {
        scars::println!("report: {}", what);
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(SleeperF, HolderF)]
fn init() {
    set_fault_hook(|report| {
        if report.error.code() != RuntimeError::TIME_OVERFLOW {
            scars_test::expect_fault(report, RuntimeError::TIME_OVERFLOW)
        }
        let kernel = report.kernel;

        let core = kernel.core_state();
        check(core.interrupt_lock_depth == 0, "interrupt lock held");
        check(!core.preempt_locked, "preempt lock held");

        match kernel.context() {
            FaultContext::Thread(thread) => {
                check(thread.name == "holder", "faulting thread");
                check(thread.state == ThreadState::Running, "holder state");
                check(
                    thread.base_priority == PriorityInfo::Thread(3),
                    "base priority",
                );
                check(
                    thread.active_priority == PriorityInfo::Thread(6),
                    "active priority",
                );
                check(thread.stack_intact, "holder stack");
            }
            _ => check(false, "faulting context"),
        }

        let mut locks = 0;
        kernel.held_locks(&mut |lock| {
            match locks {
                0 => {
                    check(lock.kind == LockKind::Nesting, "first lock kind");
                    check(
                        lock.ceiling == Some(PriorityInfo::Thread(6)),
                        "nesting ceiling",
                    );
                }
                1 => {
                    check(lock.kind == LockKind::Ceiling, "second lock kind");
                    check(lock.address.is_some(), "scoped lock address");
                    check(
                        lock.ceiling == Some(PriorityInfo::Thread(5)),
                        "scoped ceiling",
                    );
                }
                _ => check(false, "extra lock"),
            }
            locks += 1;
        });
        check(locks == 2, "lock count");

        let (mut holder, mut sleeper, mut idle) = (false, false, false);
        kernel.threads(&mut |thread| match thread.name {
            "holder" => holder = thread.state == ThreadState::Running,
            "sleeper" => sleeper = thread.state == ThreadState::Blocked,
            "[idle]" => idle = true,
            _ => {}
        });
        check(holder, "holder listed running");
        check(sleeper, "sleeper listed blocked");
        check(idle, "idle thread listed");

        scars_test::test_succeed()
    });

    SLEEPER
        .init(SLEEPER_STACK.init())
        .attach(|| {
            scars::delay(Duration::MAX);
            scars_test::test_fail()
        })
        .start();

    HOLDER
        .init(HOLDER_STACK.init())
        .attach(|| {
            let _guard = Pin::static_ref(&SCOPED).lock();
            CeilingLock::<NESTING_CEILING>::with(|_| {
                scars::runtime_error!(RuntimeError::TimeOverflow);
            });
            scars_test::test_fail()
        })
        .start();
}
