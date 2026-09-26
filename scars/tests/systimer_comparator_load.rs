//! SYSTIMER comparator loading, on the ESP32-C6, as the khal's alarm
//! relies on it: a target loaded into a stopped comparator raises the
//! alarm when the counter reaches it once the comparator runs again, and
//! at once when the counter has already passed it. Exercised on
//! comparator 1 and counter unit 1, polling the raw interrupt status
//! with bounded loops.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::CoreId;
use scars::Stack;
use scars::kernel::exception::set_fault_hook;
use scars::khal::pac;
use scars::prelude::*;
use scars::sync::InterruptLock;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_test::stack;

const CHECKER_PRIORITY: Priority = Priority::thread(1);

const COMPARATOR: usize = 1;
const UNIT: usize = 1;

/// How soon after its target, or after the load of a passed one, an
/// alarm is seen.
const PROMPT: Duration = Duration::from_micros(20);

fn systimer() -> &'static pac::systimer::RegisterBlock {
    // SAFETY: the test alone drives counter unit 1 and comparator 1; the
    // shared `CONF` is modified under the interrupt lock.
    unsafe { &*pac::SYSTIMER::PTR }
}

/// Latched read of counter unit 1.
fn unit_ticks() -> u64 {
    let st = systimer();
    loop {
        st.unit_op(UNIT).write(|w| w.update().set_bit());
        while !st.unit_op(UNIT).read().value_valid().bit_is_set() {}
        let lo = st.unit_value(UNIT).lo().read().bits();
        let hi = st.unit_value(UNIT).hi().read().bits();
        if lo == st.unit_value(UNIT).lo().read().bits() {
            return ((hi as u64) << 32) | lo as u64;
        }
    }
}

/// Stop the comparator, clear its alarm, load `target` and run it again.
fn load(target: u64) {
    let st = systimer();
    InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
        st.conf().modify(|_, w| w.target1_work_en().clear_bit());
        st.int_clr().write(|w| w.target1().clear_bit_by_one());
        st.trgt(COMPARATOR)
            .lo()
            .write(|w| unsafe { w.bits(target as u32) });
        st.trgt(COMPARATOR)
            .hi()
            .write(|w| unsafe { w.bits((target >> 32) as u32) });
        st.comp_load(COMPARATOR).write(|w| w.load().set_bit());
        st.conf().modify(|_, w| w.target1_work_en().set_bit());
    });
}

/// A counter value read once the comparator's alarm is seen raised,
/// polling until `until`; `None` if it is not raised by then.
fn alarm_seen_by(until: u64) -> Option<u64> {
    loop {
        if systimer().int_raw().read().target1().bit_is_set() {
            return Some(unit_ticks());
        }
        if unit_ticks() > until {
            return None;
        }
    }
}

type CheckerF = impl ThreadFn;

static CHECKER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static CHECKER: Thread<CHECKER_PRIORITY, CheckerF> = Thread::new("checker");

#[scars::init]
#[define_opaque(CheckerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    CHECKER
        .init(CHECKER_STACK.init())
        .attach(|| {
            let st = systimer();
            st.target_conf(COMPARATOR)
                .write(|w| w.timer_unit_sel().set_bit().period_mode().clear_bit());
            InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
                st.conf().modify(|_, w| w.timer_unit1_work_en().set_bit());
            });

            // A target ahead of the counter alarms when reached.
            let target = unit_ticks() + Duration::from_micros(200).as_ticks();
            load(target);
            let seen = alarm_seen_by(target + PROMPT.as_ticks());
            assert!(seen.is_some_and(|seen| seen >= target));

            // A passed target alarms at once, however little it passed.
            for passed_by in [1, 3, Duration::from_micros(100).as_ticks()] {
                load(unit_ticks() - passed_by);
                let seen = alarm_seen_by(unit_ticks() + PROMPT.as_ticks());
                assert!(seen.is_some());
            }

            InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
                st.conf().modify(|_, w| w.target1_work_en().clear_bit());
            });
            scars_test::test_succeed()
        })
        .start();
}
