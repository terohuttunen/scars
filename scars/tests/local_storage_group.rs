//! Two event handlers and an executor share a storage group: the
//! executor and one handler join by the group static, the other handler
//! by the first handler's handle. The handlers name the executor with
//! `with_executor`. The task is spawned through the executor's handle.
//! Each handler forwards an event to the executor through
//! `LocalExecutor::borrow()`, and the task takes them in turn. A cell the
//! first handler's builder linked is read by the second handler and by
//! the task through the running context.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::events::{EventHandler, EventHandlerFn, Events};
use scars::local::{ConstLocalCell, LocalStorage, StorageGroup};
use scars::prelude::*;
use scars::task::{EventHandlerExecutor, LocalExecutor, WaitForEvents, task_pool::TaskPool};

const PRIORITY: Priority = Priority::interrupt(1);
const RAISE: Events = 1 << 0;
const FIRST: Events = 1 << 0;
const SECOND: Events = 1 << 1;

type FirstF = impl EventHandlerFn;
type SecondF = impl EventHandlerFn;
type TaskF = impl core::future::Future<Output = ()>;

static IO: StorageGroup<PRIORITY> = StorageGroup::new();
static EXECUTOR: EventHandlerExecutor<PRIORITY> = EventHandlerExecutor::new();
static FIRST_HANDLER: EventHandler<PRIORITY, FirstF> = EventHandler::new();
static SECOND_HANDLER: EventHandler<PRIORITY, SecondF> = EventHandler::new();
static POOL: TaskPool<TaskF, 1> = TaskPool::new();

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Tag(u32);
static TAG: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(42));

#[scars::init]
#[define_opaque(FirstF, SecondF, TaskF)]
fn init() {
    let executor = EXECUTOR.init().share_storage_with(&IO).build();

    let first = FIRST_HANDLER
        .init()
        .with_const_local(&TAG)
        .share_storage_with(&IO)
        .with_executor(&executor)
        .attach(|| LocalExecutor::borrow().send_events(FIRST));
    let second = SECOND_HANDLER
        .init()
        .share_storage_with(&first)
        .with_executor(&executor)
        .attach(|| {
            assert_eq!(LocalStorage::get::<Tag>(), Some(Tag(42)));
            LocalExecutor::borrow().send_events(SECOND)
        });
    let second_sender = second.sender();
    let task = POOL.alloc().unwrap().attach(|| async move {
        WaitForEvents::new(FIRST).await;
        assert_eq!(LocalStorage::get::<Tag>(), Some(Tag(42)));
        second_sender.send_events(RAISE);
        WaitForEvents::new(SECOND).await;
        scars_test::test_succeed();
    });
    let _ = executor.spawn(task);

    first.send_events(RAISE);
}
