//! Execution time of the kernel's event dispatch and lock sections,
//! averaged over `N` operations, for comparing kernel configurations:
//!
//! - `event_dispatch`: an event sent from the idle thread to an event
//!   handler, until the handler has run.
//! - `handler_ceiling_section`, `handler_interrupt_lock_section`: an empty
//!   section in an event handler.
//! - With `multithreading`, `thread_ceiling_section` and
//!   `preempt_section`: an empty section in a thread. With `raii-locks`,
//!   `ceiling_mutex_guard`: a `CeilingMutex` lock and release.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use core::hint::black_box;
use scars::CoreId;
use scars::events::{EventHandler, EventHandlerFn, Events};
use scars::prelude::*;
use scars::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use scars::sync::{CeilingLock, InterruptLock};
use scars::time::Instant;

const PRIO: Priority = Priority::interrupt(1);
const N: u32 = 10_000;
const RUN: Events = 1 << 0;

static DISPATCHED: AtomicU32 = AtomicU32::new(0);
static CEILING_NS: AtomicU64 = AtomicU64::new(0);
static IRQ_LOCK_NS: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicBool = AtomicBool::new(false);

type CountF = impl EventHandlerFn;
type SectionsF = impl EventHandlerFn;
static COUNT: EventHandler<PRIO, CountF> = EventHandler::new();
static SECTIONS: EventHandler<PRIO, SectionsF> = EventHandler::new();

fn report(name: &str, total_ns: u64) {
    scars_bench::report(name, &scars_bench::Measurement::from_total_ns(total_ns, N));
}

#[cfg(feature = "multithreading")]
mod threads {
    use super::*;
    use scars::Stack;
    use scars::sync::PreemptLock;
    use scars::thread::{Thread, ThreadFn};

    const CEIL: Priority = Priority::thread(3);
    #[cfg(feature = "raii-locks")]
    static MUTEX: scars::sync::CeilingMutex<u32, CEIL> = scars::sync::CeilingMutex::new(0);

    #[cfg(not(feature = "khal-sim"))]
    const STACK_SIZE: usize = 768;
    #[cfg(feature = "khal-sim")]
    const STACK_SIZE: usize = 16384;

    pub type RunnerF = impl ThreadFn;
    static STACK: Stack<STACK_SIZE> = Stack::new();
    static RUNNER: Thread<{ Priority::thread(2) }, RunnerF> = Thread::new("runner");

    #[define_opaque(RunnerF)]
    pub fn start() {
        RUNNER
            .init(STACK.init())
            .attach(|| {
                let start = Instant::now();
                for _ in 0..N {
                    CeilingLock::<CEIL>::with(|_| black_box(()));
                }
                report(
                    "thread_ceiling_section",
                    (Instant::now() - start).as_nanos(),
                );

                let start = Instant::now();
                for _ in 0..N {
                    PreemptLock::<{ CoreId::DEFAULT }>::with(|_| black_box(()));
                }
                report("preempt_section", (Instant::now() - start).as_nanos());

                #[cfg(feature = "raii-locks")]
                {
                    let start = Instant::now();
                    for _ in 0..N {
                        let guard = MUTEX.lock();
                        black_box(&*guard);
                        drop(guard);
                    }
                    report("ceiling_mutex_guard", (Instant::now() - start).as_nanos());
                }
                scars_bench::bench_done()
            })
            .start();
    }
}

#[scars::init]
#[define_opaque(CountF, SectionsF)]
fn init() {
    let count = COUNT.init().attach(|| {
        DISPATCHED.fetch_add(1, Ordering::SeqCst);
    });
    let sections = SECTIONS.init().attach(|| {
        let start = Instant::now();
        for _ in 0..N {
            CeilingLock::<PRIO>::with(|_| black_box(()));
        }
        CEILING_NS.store((Instant::now() - start).as_nanos(), Ordering::SeqCst);
        let start = Instant::now();
        for _ in 0..N {
            InterruptLock::<{ CoreId::DEFAULT }>::with(|_| black_box(()));
        }
        IRQ_LOCK_NS.store((Instant::now() - start).as_nanos(), Ordering::SeqCst);
        DONE.store(true, Ordering::SeqCst);
    });

    let start = Instant::now();
    for i in 0..N {
        count.send_events(RUN);
        while DISPATCHED.load(Ordering::SeqCst) == i {}
    }
    report("event_dispatch", (Instant::now() - start).as_nanos());

    sections.send_events(RUN);
    while !DONE.load(Ordering::SeqCst) {}
    report("handler_ceiling_section", CEILING_NS.load(Ordering::SeqCst));
    report(
        "handler_interrupt_lock_section",
        IRQ_LOCK_NS.load(Ordering::SeqCst),
    );

    #[cfg(feature = "multithreading")]
    threads::start();
    #[cfg(not(feature = "multithreading"))]
    scars_bench::bench_done();
}
