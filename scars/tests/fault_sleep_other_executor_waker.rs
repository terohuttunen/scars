//! Polling a `Sleep` with the waker of a task whose executor polls in
//! another context raises `ForeignWaker`. A thread parks a task on its
//! executor and waits in `block_on`; a task on a second thread's
//! executor polls a pending `Sleep` with the parked task's waker. The
//! fault hook tells a runtime error, which carries the location that
//! raised it, from a hardware fault, which carries none; a return from
//! the poll fails the test.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::future::{Future, Pending};
use core::pin::pin;
use core::task::{Context, Waker};
use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::sync::OnceLock;
use scars::task::{Sleep, TaskPool, ThreadExecutor};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

/// Above the sleeper's, so the parker parks its task first.
const PARKER_PRIORITY: Priority = Priority::thread(4);
const SLEEPER_PRIORITY: Priority = Priority::thread(3);

type ParkerF = impl ThreadFn;
static PARKER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static PARKER: Thread<PARKER_PRIORITY, ParkerF> = Thread::new("parker");

type SleeperThreadF = impl ThreadFn;
static SLEEPER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static SLEEPER: Thread<SLEEPER_PRIORITY, SleeperThreadF> = Thread::new("sleeper");

static PARKER_EXECUTOR: ThreadExecutor = ThreadExecutor::new();
static SLEEPER_EXECUTOR: ThreadExecutor = ThreadExecutor::new();

static PARKED_POOL: TaskPool<Pending<()>, 1> = TaskPool::new();
static PARKED_WAKER: OnceLock<Waker> = OnceLock::new();

type SleeperF = impl Future<Output = ()>;
static SLEEPER_POOL: TaskPool<SleeperF, 1> = TaskPool::new();

#[define_opaque(SleeperF)]
fn sleeper(waker: &'static Waker) -> SleeperF {
    async move {
        let mut sleep = pin!(Sleep::sleep(Duration::from_secs(1)));
        // A waker of a task on the parker's executor: must raise
        // ForeignWaker.
        let _ = sleep.as_mut().poll(&mut Context::from_waker(waker));
        scars_test::test_fail()
    }
}

#[scars::init]
#[define_opaque(ParkerF, SleeperThreadF)]
fn init() {
    set_fault_hook(|info| {
        if info.location.is_some() {
            scars_test::test_succeed()
        } else {
            scars_test::test_fail()
        }
    });

    PARKER
        .init(PARKER_STACK.init())
        .attach(|| {
            let executor = PARKER_EXECUTOR.init().build();
            let parked = PARKED_POOL.alloc().unwrap().attach(core::future::pending);
            let _ = PARKED_WAKER.set(parked.as_ref().waker());
            executor.block_on(parked);
            scars_test::test_fail()
        })
        .start();

    SLEEPER
        .init(SLEEPER_STACK.init())
        .attach(|| {
            let executor = SLEEPER_EXECUTOR.init().build();
            let waker = PARKED_WAKER.get().expect("the parker runs first");
            executor.block_on(SLEEPER_POOL.alloc().unwrap().attach(|| sleeper(waker)));
            scars_test::test_fail()
        })
        .start();
}
