//! A `TimerSet` of two timers on one kernel timer: the green LED blinks
//! from a periodic timer whose closure returns its next deadline, and
//! the red LED lights once from a one-shot. The user button cancels
//! the blink from its interrupt handler through the timer's handle.
//!
//! Tested on STM32F429I-DISC1: LD3 on PG13, LD4 on PG14, button on PA0.
#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]
#![feature(type_alias_impl_trait)]
use scars::Priority;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::khal::{Interrupt, Peripherals, pac};
use scars::time::{Duration, Instant};
use scars::timer::{TimerSet, TimerTuple};

const TIMER_PRIORITY: Priority = Priority::interrupt(2);
const EXTI0_PRIORITY: Priority = Priority::interrupt(1);
const BLINK_PERIOD: Duration = Duration::from_millis(250);
const RED_AFTER: Duration = Duration::from_secs(3);

type TimersF = impl TimerTuple;
type ButtonF = impl InterruptHandlerFn;

static TIMERS: TimerSet<TIMER_PRIORITY, TimersF> = TimerSet::new();
static BUTTON: InterruptHandler<EXTI0_PRIORITY, ButtonF> = InterruptHandler::new();

/// The LED port, reached from the timer closures and the button handler.
/// BSRR writes are single stores, so no context sees a partial update.
fn gpiog() -> &'static <pac::GPIOG as core::ops::Deref>::Target {
    // SAFETY: the register block is memory-mapped for the program's
    // lifetime, and the accessors go through volatile reads and writes.
    unsafe { &*pac::GPIOG::ptr() }
}

#[scars::init]
#[define_opaque(TimersF, ButtonF)]
fn init() {
    let Peripherals {
        RCC,
        SYSCFG,
        EXTI,
        GPIOG,
        ..
    } = Peripherals::take().unwrap();
    RCC.ahb1enr().modify(|_, w| w.gpiogen().set_bit());
    GPIOG
        .moder()
        .modify(|_, w| w.moder13().output().moder14().output());

    // EXTI0 from PA0, rising edge.
    SYSCFG.exticr1().write(|w| unsafe { w.exti0().bits(0) });
    EXTI.imr().write(|w| w.mr0().set_bit());
    EXTI.rtsr().write(|w| w.tr0().set_bit());

    let (blink, red) = TIMERS.init().attach((
        |deadline| {
            if gpiog().odr().read().odr13().bit_is_set() {
                gpiog().bsrr().write(|w| w.br13().set_bit());
            } else {
                gpiog().bsrr().write(|w| w.bs13().set_bit());
            }
            Some(deadline + BLINK_PERIOD)
        },
        |_| {
            gpiog().bsrr().write(|w| w.bs14().set_bit());
            scars::printkln!("red on");
            None
        },
    ));

    let now = Instant::now();
    blink.arm(now + BLINK_PERIOD);
    red.arm(now + RED_AFTER);

    BUTTON
        .init(Interrupt::EXTI0 as u16)
        .attach(move || {
            EXTI.pr().write(|w| w.pr0().clear_bit_by_one());
            blink.cancel();
            gpiog().bsrr().write(|w| w.br13().set_bit());
            scars::printkln!("blink cancelled");
        })
        .enable();
}
