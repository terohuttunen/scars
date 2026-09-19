//! One [`TaskSet`] holds a producer and a consumer of different future
//! types. The producer's cell is selected by its future type, through
//! `attach` and a [`TaskSlot`] from `slot_of`, the consumer's by index
//! through `alloc`; both run on one executor. A claimed cell stays claimed
//! until the executor reclaims it, and the consumer, as the last to
//! finish, finds the producer's cell free again.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::prelude::*;
use scars::sync::AsyncChannel;
use scars::task::{EventHandlerExecutor, TaskAlloc, TaskSet, TaskSlot};

const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
const N: u32 = 8;
const WAKE: scars::events::Events = 1 << 0;

static EXECUTOR: EventHandlerExecutor<EXECUTOR_PRIORITY> = EventHandlerExecutor::new();
static CHANNEL: AsyncChannel<u32, 1> = AsyncChannel::new();

type ProducerF = impl core::future::Future<Output = ()>;
type ConsumerF = impl core::future::Future<Output = ()>;
static TASKS: TaskSet<(ProducerF, ConsumerF)> = TaskSet::new();

#[define_opaque(ProducerF)]
fn producer(channel: &'static AsyncChannel<u32, 1>) -> ProducerF {
    async move {
        for i in 0..N {
            channel.send(i).await;
        }
    }
}

#[define_opaque(ConsumerF)]
fn consumer(channel: &'static AsyncChannel<u32, 1>, producer: TaskSlot<ProducerF>) -> ConsumerF {
    async move {
        for expected in 0..N {
            let item = channel.recv().await;
            assert_eq!(item, expected);
        }
        // The producer's handle was dropped at spawn, and its last send
        // completed before this task's last receive, so the executor has
        // reclaimed its cell by the poll that runs this.
        assert!(producer.alloc().is_some());
        scars_test::test_succeed();
    }
}

#[scars::init]
fn init() {
    let executor = EXECUTOR.init().publish().build();
    let producer_slot: TaskSlot<ProducerF> = TASKS.slot_of();

    let _ = executor.spawn(TASKS.attach(|| producer(&CHANNEL)).unwrap());
    assert!(TASKS.alloc::<0>().is_none());
    assert!(producer_slot.alloc().is_none());

    let _ = executor.spawn(
        TASKS
            .alloc::<1>()
            .unwrap()
            .attach(|| consumer(&CHANNEL, producer_slot)),
    );
    assert!(TASKS.alloc::<1>().is_none());

    executor.send_events(WAKE);
}
