//! Blinks the nRF52840 DK's LED1 at 1 Hz from a thread that sleeps on the
//! kernel timer. LED1 hangs off P0.13, active-low.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]
use scars::Stack;
use scars::khal::Peripherals;
use scars::prelude::*;
use scars::thread::ThreadFn;
use scars::time::Duration;

/// LED1's pin on port 0.
const LED1: usize = 13;

type BlinkF = impl ThreadFn;

#[scars::init]
#[define_opaque(BlinkF)]
fn init() {
    let Peripherals { P0, .. } = Peripherals::take().unwrap();
    P0.outset.write(|w| unsafe { w.bits(1 << LED1) });
    P0.pin_cnf[LED1].write(|w| w.dir().output());

    static STACK: Stack<1024> = Stack::new();
    static BLINK: Thread<{ Priority::thread(1) }, BlinkF> = Thread::new("blink");
    let _ = BLINK
        .init(STACK.init())
        .attach(move || {
            let mut lit = false;
            loop {
                lit = !lit;
                if lit {
                    P0.outclr.write(|w| unsafe { w.bits(1 << LED1) });
                } else {
                    P0.outset.write(|w| unsafe { w.bits(1 << LED1) });
                }
                scars::println!("led {}", lit);
                scars::delay(Duration::from_millis(500));
            }
        })
        .start();
}
