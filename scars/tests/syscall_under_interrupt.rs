//! A syscall reaches the kernel with the arguments its caller passed
//! when an interrupt arrives while the SVCall exception is entered: the
//! interrupt, of higher priority, is taken first, and SVCall
//! tail-chains after it. The runner starts a one-pulse timer and
//! delays until a deadline, at a sweep of offsets between the timer's
//! update interrupt and the delay's syscall; no delay returns before
//! its deadline.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::interrupt::{InterruptHandler, InterruptHandlerFn};
use scars::kernel::exception::set_fault_hook;
use scars::khal::pac::Interrupt;
use scars::prelude::*;
use scars::sync::atomic::{AtomicU32, Ordering};
use scars::thread::{Thread, ThreadFn};
use scars::time::{Duration, Instant};
use scars_test::stack;

const IRQ_PRIORITY: Priority = Priority::interrupt(1);
const RUNNER_PRIORITY: Priority = Priority::thread(1);

/// TIM6, a basic timer nothing else drives.
const IRQ: Interrupt = Interrupt::TIM6_DAC;
const TIM6: usize = 0x4000_1000;
const TIM_CR1: *mut u32 = TIM6 as *mut u32;
const TIM_DIER: *mut u32 = (TIM6 + 0x0C) as *mut u32;
const TIM_SR: *mut u32 = (TIM6 + 0x10) as *mut u32;
const TIM_EGR: *mut u32 = (TIM6 + 0x14) as *mut u32;
const TIM_CNT: *mut u32 = (TIM6 + 0x24) as *mut u32;
const TIM_PSC: *mut u32 = (TIM6 + 0x28) as *mut u32;
const TIM_ARR: *mut u32 = (TIM6 + 0x2C) as *mut u32;
const RCC_APB1ENR: *mut u32 = 0x4002_101C as *mut u32;
const RCC_APB1ENR_TIM6EN: u32 = 1 << 4;
const CR1_CEN: u32 = 1 << 0;
const CR1_URS: u32 = 1 << 2;
const CR1_OPM: u32 = 1 << 3;
const DIER_UIE: u32 = 1 << 0;
const EGR_UG: u32 = 1 << 0;

/// `ICSR.VECTPENDING`, the highest-priority pending exception, and the
/// SVCall exception's number.
const ICSR: *const u32 = 0xE000_ED04 as *const u32;
const SVCALL_EXCEPTION: u32 = 11;

/// Timer periods swept, in timer ticks of one core cycle each.
const MAX_PERIOD: u32 = 400;

/// How far ahead of the call each delay's deadline is.
const DELAY: Duration = Duration::from_millis(5);

static IRQ_RUNS: AtomicU32 = AtomicU32::new(0);
/// Runs that found SVCall pending: taken ahead of the SVCall exception.
static AHEAD: AtomicU32 = AtomicU32::new(0);

type IrqF = impl InterruptHandlerFn;
type RunnerF = impl ThreadFn;

static IRQ_HANDLER: InterruptHandler<IRQ_PRIORITY, IrqF> = InterruptHandler::new();
static RUNNER_STACK: Stack<{ stack::SMALL }> = Stack::new();
static RUNNER: Thread<RUNNER_PRIORITY, RunnerF> = Thread::new("runner");

/// Start TIM6 for one update interrupt `period` ticks on.
fn start(period: u32) {
    // SAFETY: TIM6's registers; the timer is stopped, and the last
    // write starts it.
    unsafe {
        TIM_ARR.write_volatile(period);
        TIM_CNT.write_volatile(0);
        TIM_CR1.write_volatile(CR1_CEN | CR1_URS | CR1_OPM);
    }
}

#[scars::init]
#[define_opaque(IrqF, RunnerF)]
fn init() {
    set_fault_hook(|_| scars_test::test_fail());

    // SAFETY: TIM6's clock enable and registers, which nothing else
    // touches. The update event loads the prescaler; the status write
    // clears the flag it sets.
    unsafe {
        RCC_APB1ENR.write_volatile(RCC_APB1ENR.read_volatile() | RCC_APB1ENR_TIM6EN);
        let _ = RCC_APB1ENR.read_volatile();
        TIM_CR1.write_volatile(CR1_URS | CR1_OPM);
        TIM_PSC.write_volatile(0);
        TIM_EGR.write_volatile(EGR_UG);
        TIM_SR.write_volatile(0);
        TIM_DIER.write_volatile(DIER_UIE);
    }

    IRQ_HANDLER
        .init(IRQ as u16)
        .attach(|| {
            // SAFETY: TIM6's status register; the write clears the
            // update flag.
            unsafe { TIM_SR.write_volatile(0) };
            // SAFETY: a read of the interrupt control state.
            if (unsafe { ICSR.read_volatile() } >> 12) & 0x1FF == SVCALL_EXCEPTION {
                AHEAD.fetch_add(1, Ordering::SeqCst);
            }
            IRQ_RUNS.fetch_add(1, Ordering::SeqCst);
        })
        .enable();

    RUNNER
        .init(RUNNER_STACK.init())
        .attach(|| {
            let mut early = 0;
            for period in 1..MAX_PERIOD {
                let deadline = Instant::now() + DELAY;
                start(period);
                scars::delay_until(deadline);
                if Instant::now() < deadline {
                    early += 1;
                }
                while IRQ_RUNS.load(Ordering::SeqCst) < period {}
            }
            let ahead = AHEAD.load(Ordering::SeqCst);
            scars::printkln!(
                "interrupts ahead of svcall: {}, delays returned early: {}",
                ahead,
                early
            );
            assert!(ahead > 0, "no interrupt was taken ahead of SVCall");
            assert_eq!(early, 0);
            scars_test::test_succeed()
        })
        .start();
}
