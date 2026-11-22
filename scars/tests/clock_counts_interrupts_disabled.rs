//! The monotonic clock counts the time interrupts stay disabled, also
//! across several wraps of a 16-bit timer behind it. `init` doubles a
//! busy loop's chunk count until one interrupt-lock section of it takes
//! `CALIBRATION`, keeps the fastest of `ROUNDS` such sections, runs the
//! loop for `SPAN` inside one section, and fails when the clock advanced
//! across that section by less than half of `SPAN`. `SPAN` covers three
//! wraps of 2^16 ticks at 1 MHz.
#![no_std]
#![no_main]

use core::hint::black_box;
use scars::CoreId;
use scars::kernel::exception::set_fault_hook;
use scars::sync::InterruptLock;
use scars::time::{Duration, Instant};

const SPAN: Duration = Duration::from_millis(200);
const CALIBRATION: Duration = Duration::from_millis(5);
const ROUNDS: u32 = 5;
const CHUNK: u32 = 100;

#[inline(never)]
fn spin_chunk() {
    for i in 0..CHUNK {
        black_box(i);
    }
}

/// The clock's advance across `chunks` busy-loop chunks, inside one
/// interrupt-lock section.
fn timed(chunks: u64) -> Duration {
    InterruptLock::<{ CoreId::DEFAULT }>::with(|_| {
        let start = Instant::now();
        for _ in 0..chunks {
            spin_chunk();
        }
        Instant::now().duration_since(start)
    })
}

#[scars::init]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    let mut chunks = 1u64;
    while timed(chunks) < CALIBRATION {
        chunks *= 2;
    }
    let fastest = (0..ROUNDS).map(|_| timed(chunks)).min().unwrap();
    let total = chunks * SPAN.as_ticks() / fastest.as_ticks();

    let elapsed = timed(total);
    scars::printkln!("{} us across {} chunks", elapsed.as_micros(), total);
    if elapsed < SPAN / 2u32 {
        scars_test::test_fail();
    }
    scars_test::test_succeed()
}
