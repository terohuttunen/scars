//! A delay whose deadline lies near a multiple of 2^16 ticks returns
//! within `LATE` of it. A khal whose low timer is 16 bits wide carries
//! into the timer above it at each wrap and matches the alarm's low 16
//! bits once per wrap, so the delayer issues each delay `offset` ticks
//! ahead of a wrap of the clock's low 16 bits, for a span of `span`
//! ticks, sweeping both until some wrap falls inside the kernel's arming
//! of the alarm. A clock that takes longer than 70 ms
//! over 2^16 ticks wraps the widest power of two it covers in 70 ms.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::prelude::*;
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

/// Ticks per wrap of a 16-bit counter, halved until a wrap takes at most
/// 70 ms of the clock.
const WRAP: u64 = {
    let mut wrap = 1 << 16;
    while wrap > Duration::from_millis(70).as_ticks() {
        wrap >>= 1;
    }
    wrap
};
/// How long past its deadline a delay may return.
const LATE: Duration = Duration::from_millis(40);

type DelayerF = impl ThreadFn;

static DELAYER_STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static DELAYER: Thread<{ Priority::thread(2) }, DelayerF> = Thread::new("delayer");

/// The clock's ticks below the next multiple of `WRAP`.
fn to_wrap() -> u64 {
    WRAP - Instant::now().as_ticks() % WRAP
}

/// Spin until `offset` ticks ahead of a wrap, or until the wrap when the
/// clock reads past that point without stopping at it.
fn spin_to(offset: u64) {
    // Clear of the approach to the wrap, so the spin stops at the next one.
    while to_wrap() <= offset + 200 {}
    let mut previous = to_wrap();
    loop {
        let remaining = to_wrap();
        if remaining > previous || remaining <= offset + 1 {
            break;
        }
        previous = remaining;
    }
}

#[scars::init]
#[define_opaque(DelayerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    DELAYER
        .init(DELAYER_STACK.init())
        .attach(|| {
            for offset in (0..=400).step_by(20) {
                for span in (0..=600).step_by(40) {
                    spin_to(offset);
                    let deadline = Instant::now() + Duration::from_ticks(span);
                    scars::delay_until(deadline);
                    let late = Instant::now().saturating_duration_since(deadline);
                    if late > LATE {
                        scars::printkln!(
                            "a delay of {} ticks issued {} ticks before a wrap returned {} ticks late",
                            span,
                            offset,
                            late.as_ticks()
                        );
                        scars_test::test_fail()
                    }
                }
            }
            scars_test::test_succeed()
        })
        .start();
}
