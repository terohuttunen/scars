//! The monotonic clock never reads earlier than a previous reading,
//! also while interrupts are disabled across a carry between the
//! hardware timers behind it. `init` waits until the clock is within
//! `LEAD` of a multiple of `WRAP_TICKS`, where the STM32F1 clock's
//! 16-bit low timer carries into the timer above it, or not at all where
//! `LEAD` spans more ticks than `WRAP_TICKS`, then reads the clock in a
//! loop inside an interrupt-lock section until it has advanced by
//! `SPAN`, and fails at the first reading earlier than the one before
//! it.
#![no_std]
#![no_main]

use scars::CoreId;
use scars::kernel::exception::set_fault_hook;
use scars::sync::InterruptLock;
use scars::time::{Duration, Instant};

const WRAP_TICKS: u64 = 1 << 16;
const SPAN: Duration = Duration::from_millis(10);
const LEAD: Duration = Duration::from_millis(5);

#[scars::init]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    while Instant::now().as_ticks() % WRAP_TICKS < WRAP_TICKS.saturating_sub(LEAD.as_ticks()) {
        core::hint::spin_loop();
    }
    let backwards = InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
        let start = Instant::now();
        let mut previous = start;
        loop {
            let now = Instant::now();
            if now < previous {
                return Some((previous, now));
            }
            if now.duration_since(start) >= SPAN {
                return None;
            }
            previous = now;
        }
    });
    if let Some((previous, now)) = backwards {
        scars::printkln!(
            "clock went back {} us",
            previous.duration_since(now).as_micros()
        );
        scars_test::test_fail();
    }
    scars_test::test_succeed()
}
