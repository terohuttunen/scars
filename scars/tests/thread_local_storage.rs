//! A thread's builder links cells into the thread's namespace; the
//! thread reads them through `LocalStorage`, and a second thread with
//! its own namespace does not see them.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::local::{ConstLocalCell, LocalCell, LocalStorage};
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};

#[cfg(not(feature = "khal-sim"))]
const STACK_SIZE: usize = 1024 * 2;
#[cfg(feature = "khal-sim")]
const STACK_SIZE: usize = 16384;

const READER_PRIORITY: Priority = Priority::thread(2);
const OTHER_PRIORITY: Priority = Priority::thread(1);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Tag(u32);
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Limit(u32);

type ReaderF = impl ThreadFn;
type OtherF = impl ThreadFn;

static TAG: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(42));
static LIMIT: LocalCell<Limit> = LocalCell::new();

static READER_STACK: Stack<STACK_SIZE> = Stack::new();
static READER: Thread<READER_PRIORITY, ReaderF> = Thread::new("reader");
static OTHER_STACK: Stack<STACK_SIZE> = Stack::new();
static OTHER: Thread<OTHER_PRIORITY, OtherF> = Thread::new("other");

#[scars::init]
#[define_opaque(ReaderF, OtherF)]
fn init() {
    // The reader runs first, at the higher priority.
    let _ = READER
        .init(READER_STACK.init())
        .with_const_local(&TAG)
        .with_local(&LIMIT, || Limit(3))
        .attach(|| {
            assert_eq!(LocalStorage::get::<Tag>(), Some(Tag(42)));
            assert_eq!(LocalStorage::get::<Limit>(), Some(Limit(3)));
            LocalStorage::with_mut::<Limit, _>(|limit| limit.0 += 1);
            assert_eq!(LocalStorage::get::<Limit>(), Some(Limit(4)));
            loop {
                scars::delay(scars::time::Duration::from_millis(100));
            }
        })
        .start();

    let _ = OTHER
        .init(OTHER_STACK.init())
        .attach(|| {
            assert_eq!(LocalStorage::get::<Tag>(), None);
            assert_eq!(LocalStorage::get::<Limit>(), None);
            scars_test::test_succeed()
        })
        .start();
}
