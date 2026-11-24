//! An interrupt enabled at the controller with no handler attached
//! raises `InterruptNotAttached` when it is taken. Exercises the fault
//! hook: the expected fault ends the test successfully, and a thread
//! running on after the pend fails it.
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]

use scars::Stack;
use scars::fault::RuntimeError;
use scars::khal::pac::Interrupt;
use scars::khal::pend_interrupt;
use scars::prelude::*;
use scars::set_fault_hook;
use scars::thread::{Thread, ThreadFn};
use scars::time::Duration;
use scars_khal::InterruptController;
use scars_test::stack;

const THREAD_PRIORITY: Priority = Priority::thread(3);

type ThreadF = impl ThreadFn;

static STACK: Stack<{ stack::MEDIUM }> = Stack::new();
static THREAD: Thread<THREAD_PRIORITY, ThreadF> = Thread::new("thread");

#[scars::init]
#[define_opaque(ThreadF)]
fn init() {
    set_fault_hook(|info| scars_test::expect_fault(info, RuntimeError::INTERRUPT_NOT_ATTACHED));

    THREAD
        .init(STACK.init())
        .attach(move || {
            let number = Interrupt::IRQ1 as u16;
            <scars::khal::HAL as InterruptController>::enable_interrupt(number);
            pend_interrupt(number);
            scars::delay(Duration::from_millis(100));
            scars_test::test_fail()
        })
        .start();
}
