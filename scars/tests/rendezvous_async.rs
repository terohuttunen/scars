//! Rendezvous between a thread and a task on an event-handler executor,
//! in both directions, plus cancellation of `async_entry`. One
//! rendezvous is ceiling-locked at the executor's priority, the other
//! interrupt-locked: both lock kinds an interrupt-context side may use.
//!
//! 1. Thread caller, task callee: `entry(21)` served by
//!    `async_accept_with`, whose service sleeps before doubling it.
//! 2. Task caller, thread callee: `async_entry(5)` served by `accept`.
//! 3. Withdrawn call: `async_entry(100)` under a 10 ms timeout with no
//!    callee accepting elapses; the following `async_entry(6)` must be
//!    the call the callee then sees.
//! 4. Abandoned call: the callee takes `async_entry(200)` and holds it
//!    for 30 ms; the caller's 10 ms timeout elapses first, the callee's
//!    result is discarded, and `async_entry(7)` waits for the slot to
//!    empty and then gets its own result.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::prelude::*;
use scars::sync::CoreInterruptLock;
use scars::sync::rendezvous::{CeilingRendezvous, LockedRendezvous};
use scars::task::{EventHandlerExecutor, Sleep, combinators::timeout, task_pool::TaskPool};
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test;

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const THREAD_PRIORITY: Priority = Priority::thread(3);
const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
/// The task side takes the lock from interrupt context.
const CEILING: Priority = EXECUTOR_PRIORITY;

type ThreadF = impl ThreadFn;
type TaskF = impl core::future::Future<Output = ()>;

static THREAD_STACK: Stack<STACK_SIZE> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");
static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

/// Thread calls, task accepts.
static mut TO_TASK: CeilingRendezvous<u32, u32, CEILING> = CeilingRendezvous::new();
/// Task calls, thread accepts.
static mut TO_THREAD: LockedRendezvous<u32, u32, CoreInterruptLock<{ CoreId::DEFAULT }>> =
    LockedRendezvous::new();

#[scars::init]
#[define_opaque(ThreadF, TaskF)]
fn init() {
    let (mut thread_entry, mut task_accept) = unsafe { (*(&raw mut TO_TASK)).split() };
    let (mut task_entry, mut thread_accept) = unsafe { (*(&raw mut TO_THREAD)).split() };

    let executor = EXECUTOR.init().publish().build();
    let task = POOL.alloc().unwrap().attach(|| async move {
        // 1. The service awaits between the take and the reply.
        task_accept
            .async_accept_with(|arg| async move {
                Sleep::sleep(Duration::from_millis(5)).await;
                arg * 2
            })
            .await;
        // 2.
        assert_eq!(task_entry.async_entry(5).await, 10);
        // 3. The thread is asleep: nobody accepts within the timeout.
        assert!(
            timeout(Duration::from_millis(10), task_entry.async_entry(100))
                .await
                .is_err()
        );
        assert_eq!(task_entry.async_entry(6).await, 12);
        // 4. The thread accepts and holds the call past the timeout.
        assert!(
            timeout(Duration::from_millis(10), task_entry.async_entry(200))
                .await
                .is_err()
        );
        assert_eq!(task_entry.async_entry(7).await, 14);
        scars_test::test_succeed();
    });
    let _ = executor.spawn(task);

    THREAD
        .init(THREAD_STACK.init())
        .attach(move || {
            // 1.
            assert_eq!(thread_entry.entry(21), 42);
            // 2.
            thread_accept.accept(|arg| arg * 2);
            // 3. Sleep through the task's withdrawn call, then serve
            // the next one; a withdrawn 100 would return 200 here.
            scars::delay(Duration::from_millis(30));
            thread_accept.accept(|arg| {
                assert_eq!(arg, 6);
                arg * 2
            });
            // 4. Take the call and outlast the caller's timeout; the
            // result is discarded, and the next call is served.
            thread_accept.accept(|arg| {
                assert_eq!(arg, 200);
                scars::delay(Duration::from_millis(30));
                arg * 2
            });
            thread_accept.accept(|arg| {
                assert_eq!(arg, 7);
                arg * 2
            });
            loop {
                scars::delay(Duration::from_secs(60));
            }
        })
        .start();
}
