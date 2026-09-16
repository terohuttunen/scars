//! Blinks the Cube's FMU LED at 1 Hz from a thread that sleeps on the
//! kernel timer. The LED hangs off PE12 as an open-drain, active-low
//! output.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]
use scars::Stack;
use scars::khal::Peripherals;
use scars::prelude::*;
use scars::thread::ThreadFn;
use scars::time::Duration;

type BlinkF = impl ThreadFn;

#[scars::init]
#[define_opaque(BlinkF)]
fn init() {
    let Peripherals { RCC, GPIOE, .. } = Peripherals::take().unwrap();
    RCC.ahb4enr().modify(|_, w| w.gpioeen().set_bit());
    GPIOE.bsrr().write(|w| w.bs12().set_bit());
    GPIOE.otyper().modify(|_, w| w.ot12().open_drain());
    GPIOE.moder().modify(|_, w| w.moder12().output());

    static STACK: Stack<1024> = Stack::new();
    static BLINK: Thread<{ Priority::thread(1) }, BlinkF> = Thread::new("blink");
    let _ = BLINK
        .init(STACK.init())
        .attach(move || {
            let mut lit = false;
            loop {
                lit = !lit;
                if lit {
                    GPIOE.bsrr().write(|w| w.br12().set_bit());
                } else {
                    GPIOE.bsrr().write(|w| w.bs12().set_bit());
                }
                scars::printkln!("led {}", lit);
                scars::delay(Duration::from_millis(500));
            }
        })
        .start();
}
