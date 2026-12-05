<p align="center">
  <img src="https://raw.githubusercontent.com/terohuttunen/scars/master/scars-logo.webp" alt="SCARS" width="660">
</p>

SCARS is a real-time operating system kernel in Rust for hard real-time
applications. It schedules threads by fixed priority with preemption,
runs interrupt handlers and threads under one priority model, and polls
async tasks on executors bound to threads and interrupt-level handlers.
Its ceiling locks follow the immediate priority ceiling protocol: they
cannot deadlock, and lower-priority code holding a ceiling lock delays
a thread or handler for at most the length of one critical section. It
runs on RISC-V, Xtensa and Arm Cortex-M microcontrollers and in a
pthreads-based simulator on Linux.

## Contents

- [Properties](#properties)
- [Supported platforms](#supported-platforms)
- [Getting started](#getting-started)
- [Program structure](#program-structure)
- [Priorities and execution contexts](#priorities-and-execution-contexts)
- [Threads](#threads)
- [Interrupt handlers](#interrupt-handlers)
- [Events and event handlers](#events-and-event-handlers)
- [Locks and the immediate priority ceiling protocol](#locks-and-the-immediate-priority-ceiling-protocol)
- [Protected objects](#protected-objects)
- [Mutexes and condition variables](#mutexes-and-condition-variables)
- [Channels and other primitives](#channels-and-other-primitives)
- [Async tasks and executors](#async-tasks-and-executors)
- [Rendezvous](#rendezvous)
- [Time and timers](#time-and-timers)
- [Local storage](#local-storage)
- [Multi-core](#multi-core)
- [Faults and runtime errors](#faults-and-runtime-errors)
- [Execution-time accounting](#execution-time-accounting)
- [Cargo features](#cargo-features)
- [Simulator and test khal](#simulator-and-test-khal)
- [Building and testing](#building-and-testing)
- [Repository layout](#repository-layout)
- [Schedulability analysis](#schedulability-analysis)
- [Ravenscar and Jorvik](#ravenscar-and-jorvik)
- [Contributing and license](#contributing-and-license)

## Properties

- **One priority model for threads and interrupts.** Every interrupt
  priority ranks above every thread priority. A ceiling lock takes its
  ceiling from either range, and the primitives built on ceiling locks
  and interrupt locks serve threads and interrupt handlers through one
  API.
- **Immediate priority ceiling protocol.** Taking a ceiling lock raises
  the holder to the lock's ceiling at once. A context above the ceiling
  may not take the lock, so a ceiling lock is never contended, never
  blocks and never deadlocks; a section holds off nothing above its
  ceiling. A ceiling lock has no wait list: the scheduler and the
  interrupt threshold hold a context off for at most one lower-priority
  section each time it becomes ready, which bounds its blocking term in
  a [schedulability analysis](#schedulability-analysis). Data behind an
  interrupt-ceiling lock is shared between threads and interrupt
  handlers with no wait on either side.
- **Static allocation, started at runtime.** Threads, handlers, stacks,
  executors and task cells are `static`s. A program claims each at
  runtime and attaches a closure that captures values from the scope it
  is built in.
- **Interrupt latency independent of the thread count.** The scheduler's
  queues change under the preempt lock, which holds off thread switches
  and leaves interrupts enabled: work that scales with the number of
  threads delays no interrupt handler.
- **Event handlers.** A software interrupt raised by sending it events
  runs at an interrupt priority without a hardware interrupt line.
- **Async executors.** Tasks run on an executor owned by a thread, or on
  one that runs as a software interrupt at an interrupt priority.
- **Per-core kernels.** On a multi-core chip each core runs its own
  scheduler; events cross cores, and every lock is per-core.

## Supported platforms

Each khal (kernel hardware abstraction layer) crate supports one chip
family. A board manifest under `boards/` binds a khal to a target, a
linker script and a runner. The khal README names the hardware the kernel
takes, the khal's limits and its configuration.

| Khal | Chip | Cores | FPU | Interrupt priorities | Boards | Target |
| --- | --- | --- | --- | --- | --- | --- |
| [`scars-khal-e310x`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-e310x/README.md) | SiFive E310 (QEMU `sifive_e`) | 1 | — | 0–6 | `e310x-qemu` | `riscv32imac-unknown-none-elf` |
| [`scars-khal-esp32c6`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-esp32c6/README.md) | ESP32-C6, high-performance core | 1 | — | 0–14 | `esp32c6` | `riscv32imac-unknown-none-elf` |
| [`scars-khal-esp32s3`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-esp32s3/README.md) | ESP32-S3 (Xtensa LX7) | 2 | single | 0–2 | `esp32s3` | `xtensa-esp32s3-none-elf` |
| [`scars-khal-nrf52840`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-nrf52840/README.md) | nRF52840 (Cortex-M4F) | 1 | single | 0–6 | `nrf52840-dk` | `thumbv7em-none-eabihf` |
| [`scars-khal-stm32f0`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-stm32f0/README.md) | STM32F051 (Cortex-M0) | 1 | — | 0–3 | `stm32f0discovery` | `thumbv6m-none-eabi` |
| [`scars-khal-stm32f1`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-stm32f1/README.md) | STM32F103 (Cortex-M3) | 1 | — | 0–14 | `nucleo-f103rb` | `thumbv7m-none-eabi` |
| [`scars-khal-stm32f4`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-stm32f4/README.md) | STM32F429, STM32F446 (Cortex-M4F) | 1 | single | 0–14 | `stm32f429i-disco`, `nucleo-f446ze` | `thumbv7em-none-eabihf` |
| [`scars-khal-stm32h7`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-stm32h7/README.md) | STM32H743, STM32H753 (Cortex-M7) | 1 | double | 0–14 | `nucleo-h753zi`, `cube-orange` | `thumbv7em-none-eabihf` |
| [`scars-khal-rp2350`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-rp2350/README.md) | RP2350 (Cortex-M33) | 2 | single | 0–14 | `pico-2`, `fruit-jam` | `thumbv8m.main-none-eabihf` |
| [`scars-khal-sim`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-sim/README.md) | Linux x86-64 process | 1 | host | 0–7 | `sim`, `sim-no-multithreading` | `x86_64-unknown-linux-gnu` |
| [`scars-khal-test`](https://github.com/terohuttunen/scars/blob/master/khal/scars-khal-test/README.md) | Synchronous mock for unit tests | 1 | host | 0–7 | `test` | `x86_64-unknown-linux-gnu` |

On the Cortex-M khals with an FPU, a thread that has used the FPU
switches with an extended frame: exception entry stacks s0–s15 and
FPSCR lazily, and the context switch saves s16–s31 into the thread's
context. On the ESP32-S3, every trap frame saves f0–f15, FCR and FSR.
The khal READMEs give the details.

## Getting started

SCARS requires the nightly toolchain that `rust-toolchain` pins. The
`esp32s3` board builds with Espressif's toolchain, `esp` 1.100 or newer
(`espup install`), which its manifest selects: upstream Rust has no
Xtensa backend. Every build, test, run and flash goes through the
workspace's `xtask`, which reads the board manifest:

```text
cargo xtask boards                                   # list the boards
cargo xtask run   --board sim --example hello        # run on the simulator
cargo xtask build --board stm32f429i-disco --example interrupt
cargo xtask flash --board stm32f429i-disco --example interrupt
cargo xtask test  --board sim                        # integration tests
```

Boards with a debug probe run under probe-rs 0.30 or newer, which needs
firmware 2.2.0 or newer on a CMSIS-DAP probe. A simulator example runs
until stopped.

A program with two threads that print at different rates, from
`examples/shared/tasking`:

```rust
#![no_std]
#![no_main]
#![feature(type_alias_impl_trait)]
use scars::Stack;
use scars::prelude::*;
use scars::thread::ThreadFn;

type LowF = impl ThreadFn;
type HighF = impl ThreadFn;

#[scars::init]
#[define_opaque(LowF, HighF)]
fn init() {
    static LOW_STACK: Stack<1024> = Stack::new();
    static LOW_THREAD: Thread<{ Priority::thread(1) }, LowF> = Thread::new("low");
    let _ = LOW_THREAD
        .init(LOW_STACK.init())
        .attach(|| {
            loop {
                scars::println!("[low]: tick");
                scars::delay(scars::time::Duration::from_millis(1000));
            }
        })
        .start();

    static HIGH_STACK: Stack<1024> = Stack::new();
    static HIGH_THREAD: Thread<{ Priority::thread(2) }, HighF> = Thread::new("high");
    let _ = HIGH_THREAD
        .init(HIGH_STACK.init())
        .attach(|| {
            loop {
                scars::println!("[high]: tick");
                scars::delay(scars::time::Duration::from_millis(500));
            }
        })
        .start();
}
```

An application depends on `scars` with the feature of its chip
(`chip-stm32f429`, `chip-rp2350`, …) or khal (`khal-sim`, `khal-e310x`,
`khal-esp32c6`, `khal-esp32s3`). `println!` writes through the khal's
output channel: defmt over RTT on the probe boards, semihosting on QEMU,
the host on the simulator.

### Application setup

An application builds with Cargo alone. Its `Cargo.toml` names the chip
feature, and its `.cargo/config.toml` names the target, the runner and
the khal's linker script, which every khal installs as `scars-khal.x` on
the link search path:

```toml
# Cargo.toml
[dependencies]
scars = { version = "0.2", features = ["chip-stm32f429"] }
defmt = "1.2"

# .cargo/config.toml
[build]
target = "thumbv7em-none-eabihf"

[target.thumbv7em-none-eabihf]
runner = "probe-rs run --chip STM32F429ZITx --connect-under-reset"
rustflags = ["-Ctarget-cpu=cortex-m4", "-Clink-arg=-Tscars-khal.x"]
```

A khal's README names the target, `rustflags` and `[env]` variables of
its boards. The khal installs its chip's memory layout as `memory.x`. A
board with another layout, a bootloader at the start of flash or another
variant of the chip, sets `SCARS_MEMORY = "app"` in `[env]`, and its
build script puts its own `memory.x`, with the regions the khal's README
names, on the link search path:

```rust
// build.rs
fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::copy("memory.x", out.join("memory.x")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");
}
```

## Program structure

A program is a `#![no_std]`, `#![no_main]` crate with one function under
`#[scars::init]`. The kernel calls it once, in the default core's idle
thread, after the khal has brought up the hardware. `init` builds the
program's threads and handlers and returns.

`init` runs at the idle thread's priority, `Thread(0)`. Starting a thread
from `init` preempts `init` at once; the remainder of `init` runs when no
started thread is ready. `init` must not block: a delay or blocking wait
there raises `RuntimeError::IdleThreadBlocked`.

Every kernel object follows one shape:

1. A `static`, built by a `const fn new`, fixes the object's type: its
   priority and core as const generics, and its closure type.
2. `init` claims the static at runtime and returns a builder. A second
   `init` of the same static panics.
3. The builder links storage, names an executor or joins a storage group,
   and `attach` installs the closure, which captures from the scope of
   the call.
4. The handle that `attach` returns starts the object: `start` for a
   thread, `enable` for an interrupt handler, `sender` and
   `send_events` for an event handler.

A closure type is named by a type alias, `type LowF = impl ThreadFn;`,
defined by the function that attaches it through `#[define_opaque(LowF)]`.
This needs `#![feature(type_alias_impl_trait)]`.

### Clock configuration

The khal brings up the clock tree before the kernel starts. On the
STM32, RP2350 and nRF52840 khals a board replaces the default tree with
a function under `#[scars::configure_clocks]`, which programs the clocks
and returns the `ClockFrequencies` they run at; the khal derives the
kernel timer's divider from them. `SCARS_TIMER_FREQ_HZ` in the build
environment sets the kernel timer's tick rate, and a timer clock that
does not divide to it raises `ClockError::TimerClock` at boot, or
`ClockError::TimerPrescaler` on the nRF52840, whose timer divides by
powers of two alone. Each khal's README lists its default tree.

```rust
#[scars::configure_clocks]
fn clocks() -> scars::khal::ClockFrequencies {
    // STM32F4: program RCC, PWR and FLASH for the board's oscillator
    scars::khal::ClockFrequencies {
        sysclk: 160_000_000,
        hclk: 160_000_000,
        pclk1: 40_000_000,
        pclk1_timer: 80_000_000, // 8 × the default 10 MHz tick
    }
}
```

## Priorities and execution contexts

`Priority::thread(n)` and `Priority::interrupt(n)` name the two ranges.
Every interrupt priority is above every thread priority.

- **Thread priorities** run from 1 to 255. `Thread(0)` is the idle
  thread's.
- **Interrupt priorities** run from 0 to the khal's
  `MAX_INTERRUPT_PRIORITY` (see [Supported platforms](#supported-platforms)).
  Interrupt priority 0 is the kernel's level: the alarm and the service
  call run there, and a handler at `interrupt(0)` shares it.
- A thread or handler whose priority lies outside these ranges fails to
  compile.

Code runs in one of five contexts:

| Context | Priority | May block | Locks it may take |
| --- | --- | --- | --- |
| Idle thread and `init` | `Thread(0)` | no | `InterruptLock`, `PreemptLock` |
| Thread | its own | yes, outside ceiling-lock sections, interrupt locks and the preempt lock | all |
| Interrupt handler | its own interrupt priority | no | `InterruptLock`, `CeilingLock` at or above its priority, `SpinLock` |
| Event handler | its own interrupt priority | no | as an interrupt handler |
| Async task | its executor's | as its executor's context; `.await` suspends the task alone | as its executor's context |

A blocking call from a context that may not block raises a runtime error:
`IdleThreadBlocked` from the idle thread, `NotInThread` from a handler,
`BlockedUnderLock` from a thread holding a ceiling lock, an interrupt
lock or the preempt lock. A thread raises `IdleThreadBlocked` and
`BlockedUnderLock` on entry to a call that may block, whether or not
the call would block: a `recv` inside a ceiling section, or from
`init`, faults with an item waiting as with the channel empty. A condition variable's `wait_while` checks each
wait its condition calls for, after it releases the mutex, and none
when the condition is false at the call.

## Threads

A thread is a `Thread<PRIO, F, CORE>` static, its stack a
`Stack<SIZE>` static. `PRIO` is a thread priority above `Thread(0)`, and
`CORE` defaults to the default core. The closure is
`FnMut() -> ! + Send + 'static`: a thread never returns.

```rust
static STACK: Stack<1024> = Stack::new();
static THREAD: Thread<{ Priority::thread(2) }, ThreadF> = Thread::new("worker");

let thread_ref = THREAD
    .init(STACK.init())
    .attach(move || loop {
        scars::delay(Duration::from_millis(500));
    })
    .start();
```

`start` makes the thread ready and returns its `ThreadRef`. The thread
calls require the `multithreading` feature:

- `scars::delay(duration)` and `scars::delay_until(instant)` block the
  calling thread until the time passes.
- `scars::thread_yield()` switches to a ready thread at or above the
  caller's priority.

The scheduler runs the highest-priority ready thread. Threads at one
priority run in arrival order, a preempted thread ahead of the rest.

`Stack::init` paints the stack with a fill pattern. Its lowest bytes are
the canary: each switch away from the thread checks that they still hold
the paint, and raises `StackOverflow` once an overflow has written them.
Above the canary, `ThreadRef::stack_peak` returns the most bytes the
thread has used, from the paint left at the stack's low end, and the
fault report shows it for every thread. The scan is O(n) in the unused
bytes and runs only on demand.

### Idle thread

Each core runs an idle thread at `Thread(0)` whenever no other thread on
the core is ready. It calls the core's idle hook in a loop: the function
under `#[scars::idle_thread_hook]` for the default core,
`#[scars::idle_thread_hook(core = N)]` for core `N`, or the platform's
default idle, `scars::idle()`.

```rust
#[scars::idle_thread_hook]
fn idle_thread_hook() {
    // the default core is idle
}
```

The hook may use `InterruptLock` and `PreemptLock`. A `CeilingLock`
raises `IdleThreadCeilingLock`, an `InheritanceLock`
`IdleThreadInheritanceLock`, and a blocking call `IdleThreadBlocked`.

Each idle thread has its own stack, which `init` and the hook run on:
1 KiB on a bare-metal target and 16 KiB on the simulator.
`SCARS_IDLE_STACK_SIZE` in the build environment sets its size in bytes,
from a board manifest's or `.cargo/config.toml`'s `[env]`. A size that
does not hold the stack's canary and the khal's `MIN_STACK_SIZE` fails
to compile. On the simulator, a size below the host's thread stack
minimum, `PTHREAD_STACK_MIN`, faults at startup.

## Interrupt handlers

An interrupt handler is an `InterruptHandler<PRIO, F, CORE>` static. `PRIO`
is an interrupt priority up to `MAX_INTERRUPT_PRIORITY`; any other priority
fails to compile. The closure is `FnMut() + Send + 'static` and runs in
interrupt context to completion. From `examples/stm32f4/interrupt`:

```rust
type F = impl InterruptHandlerFn;

static EXTI0_HANDLER: InterruptHandler<{ Priority::interrupt(1) }, F> = InterruptHandler::new();

let exti0 = EXTI0_HANDLER
    .init(Interrupt::EXTI0 as u16)
    .attach(move || {
        // Clear EXTI0 interrupt flag (write-1-to-clear)
        EXTI.pr().write(|w| w.pr0().clear_bit_by_one());
    });
exti0.enable();
```

- `init(number)` claims the handler for an interrupt line.
- `attach` installs the closure and sets the line's vector and priority.
  It runs in a thread or `init`, and raises:
  - `InterruptReserved` for a line the khal dispatches to the kernel itself
    (the khal's `KERNEL_INTERRUPTS`);
  - `InterruptAlreadyAttached` for a line with a handler on that core.
- The line stays disabled until `enable`. `enable` and `disable` raise
  `WrongCore` on another core.
- An interrupt on a line with no handler attached raises
  `InterruptNotAttached`.
- A handler that returns holding a scoped ceiling lock, an interrupt
  lock or a spin lock raises `LockHeldAtHandlerReturn`.

Interrupt and event handlers run on their core's interrupt stack.
`SCARS_ISR_STACK_SIZE` in the build environment sets its size in bytes,
rounded up to a multiple of 16, from a board manifest's or
`.cargo/config.toml`'s `[env]`; unset, the size is the khal's (see its
README). A value that is not a positive decimal number fails the build,
and a stack the RAM does not hold fails to link. On the simulator it
sets the size of each thread's signal stack.

## Events and event handlers

An event is a notification to a single recipient: a thread or an event
handler. `Events` is a `u32` bitmask, so one value names a set of events.
Sending never blocks and never fails, from any context and to any core.
A recipient keeps the events sent to it until it takes them: a thread by
waiting, an event handler by running. `EXECUTOR_WAKEUP_EVENT` is reserved
for the kernel.

An `EventHandler<PRIO, F, CORE>` is a software interrupt with no
interrupt line. Sending it events queues it on its core, where the
service call runs it at `PRIO`. From `scars/tests/local_storage_group.rs`:

```rust
const RAISE: Events = 1 << 0;

type FirstF = impl EventHandlerFn;
static FIRST_HANDLER: EventHandler<{ Priority::interrupt(1) }, FirstF> = EventHandler::new();

let first = FIRST_HANDLER.init().attach(|| {
    // runs in interrupt context
});
first.send_events(RAISE);
```

- The service call runs a core's pending handlers one at a time, in the
  order they were raised, with the interrupt threshold at each handler's
  priority.
- A handler preempts threads. Hardware interrupt handlers above its
  priority preempt it; those at or below it wait for its return.
- A handler does not preempt another event handler, and an interrupt
  ceiling held by a thread delays it.
- A handler must return; blocking in it raises
  `NotInThread`.

`sender()` gives a `Copy` `EventSender` that delivers to the handler from
any context. A thread waits for events with `WaitEvents` (`multithreading`):

| Call | Blocks | Result |
| --- | --- | --- |
| `wait` | until satisfied | the events taken |
| `wait_until` | until satisfied or the deadline | `Ok(taken)` or `WaitTimeoutError` |
| `try_wait` | never | `Ok(taken)` or `TryWaitError` |
| `peek` | never | the waited events currently outstanding |

A wait takes events only on completion: `wait_all`, the default, needs
every waited event, `wait_any` one of them.

## Locks and the immediate priority ceiling protocol

Every lock except `SpinLock` is per-core: it excludes contexts on its own
core, and names that core in its type (`CORE`, defaulting to the default
core). A per-core lock taken on another core raises `WrongCore`.

| Lock | Excludes | Taken from | Shape |
| --- | --- | --- | --- |
| `InterruptLock<CORE>` | every interrupt on the core | any context | nesting section, or a guard |
| `PreemptLock<CORE>` | thread switches; interrupts stay enabled | threads, the idle thread | nesting section |
| `CeilingLock<CEILING, CORE>` | every context at or below `CEILING` on the core | contexts at or below `CEILING` | nesting section, or a scoped guard (`raii-locks`) |
| `InheritanceLock<CORE>` | other threads, which block with priority inheritance | threads (`priority-inheritance`) | guard |
| `SpinLock` | every core, by busy-waiting | any context | guard |

A **nesting lock** is a closure-scoped section, `with(|key| ...)`.
Sections release in reverse order of acquisition, and the key opens the
`LockedCell` and `LockedRefCell` cells keyed by the lock type. A
**scoped lock** gives a guard that drops in any order.

Taking a `CeilingLock` raises the holder's active priority to the
ceiling:

- An **interrupt ceiling** sets the core's interrupt threshold, which
  masks every interrupt at or below the ceiling and the service call with
  them. A thread inside the section does not switch out, and its delays,
  waits and yields raise `BlockedUnderLock`.
- A **thread ceiling** holds the scheduler off every thread at or below
  it.

Data behind an interrupt-ceiling lock is shared by threads and handlers
at or below the ceiling. From
`scars/tests/ceiling_section_holds_off_handler.rs`, a value that a timer's
handler and a thread share:

```rust
const HANDLER_PRIORITY: Priority = Priority::interrupt(1);

static DATA: Protected<u32, CeilingLock<HANDLER_PRIORITY>> = Protected::new(0);
static TIMERS: TimerSet<HANDLER_PRIORITY, TimersF> = TimerSet::new();

// The timer's closure runs at the ceiling, in interrupt context.
let (timer,) = TIMERS.init().attach((|_| {
    DATA.with(|_, data| *data += 1);
    None
},));

// In a thread: the section masks the timer's handler until it ends.
let data = DATA.with(|_, data| *data);
```

A misuse of a ceiling lock raises a runtime error:

| Error | Misuse |
| --- | --- |
| `CeilingBelowPriority` | a caller above the ceiling |
| `IdleThreadCeilingLock` | the idle thread |
| `CeilingLockUnderInheritance` | a thread holding an inheritance lock |
| `LockAlreadyHeld` | the holder acquiring again |
| `LockNotOwned` | a release by another context |
| `LockHeldAtHandlerReturn` | a handler returning with a scoped guard held |

A ceiling above `MAX_INTERRUPT_PRIORITY` fails to compile, in
`CeilingLock` and in a `RawCeilingLock` built in a static.

## Protected objects

`Protected<T, L>`, in `scars::sync`, is a mutex whose sections nest: a
value that code reaches only inside a closure under `L`, one of the
nesting locks `CeilingLock`, `PreemptLock` and `InterruptLock`. Each
section ends before the section that encloses it, in reverse order of
entry; a guard of `Mutex` or another `Guarded` drops in any order. A
closure-scoped section needs no lock instance and links no lock list:
`CeilingLock::with` raises the caller's active priority to the ceiling
for the closure and restores it on return. `Protected` needs neither
`raii-locks` nor `multithreading`.

Its model is the Ada protected object. Over a `CeilingLock` it follows
Ada's `Ceiling_Locking`, the ceiling standing for the object's priority.
A caller above the ceiling raises `CeilingBelowPriority`, where Ada
raises `Program_Error`.

| Ada | SCARS |
| --- | --- |
| Protected object with its ceiling priority | `static P: Protected<T, CeilingLock<CEILING>>` |
| Protected procedure or function | `P.with(\|key, value\| ...)` |
| Entry and its barrier | `P.with_barrier(...)` in a thread, `P.async_with_barrier(...)` in a task |
| Timed entry call | `P.with_barrier_until(deadline, ...)` |
| Entry queue | A `Notify<L>` the barrier arms |
| Protected procedure attached to an interrupt | An interrupt handler calling `P.with` under an interrupt ceiling |

- `with` runs the closure with exclusive access, in any context that may
  take `L`; every access is exclusive, a function's included. Entering
  a `Protected` from inside its own closure raises `LockAlreadyHeld`;
  `try_with` returns `WouldBlock` for it and when `L` is unavailable.
- `with_key` runs under a key the caller already holds, so values under
  the same lock type share one section. `get_mut` reaches the value
  through `&mut self`, with no lock.
- A barrier closure is the entry's barrier and body in one section: it
  returns `BarrierResult::Done(r)` when the condition holds, after
  acting on the value, or arms a `Notify<L>` and returns
  `BarrierResult::Wait`. The waiter suspends with `L` released and runs
  the closure again when notified, so the code that changes the value
  calls `notify_one` or `notify_all`. One `Protected` serves any number
  of barriers, on one `Notify` or several, and a `Notify` queues any
  number of waiters, highest priority first.
- `with_barrier` and `with_barrier_until` run in a thread, and need
  `multithreading`. `async_with_barrier` runs in a task, arms with
  `Notify::async_arm`, and needs `async` as well; its closure runs in
  the executor's context and must not block.
- `PinProtected<T, L>` is the pinned form: its closures receive
  `Pin<&mut T>`, so a value that is not `Unpin` stays in place. It has
  `with`, `try_with` and `with_key`.

From `scars/tests/notify.rs`, a waiter that takes a unit once one is
there:

```rust
const WAITER_PRIORITY: Priority = Priority::thread(5);
const NOTIFIER_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = WAITER_PRIORITY;

static DATA: Protected<u32, CeilingLock<CEILING>> = Protected::new(0);
static NOTIFY: Notify<CeilingLock<CEILING>> = Notify::new();

// The waiter's thread
let taken = DATA.with_barrier(|key, d| {
    if *d > 0 {
        let v = *d;
        *d -= 1;
        BarrierResult::Done(v)
    } else {
        BarrierResult::Wait(NOTIFY.arm(key))
    }
});

// The notifier's thread
DATA.with(|_, d| {
    *d = 5;
    NOTIFY.notify_one();
});
```

From `scars/tests/async_barrier_interrupt.rs`, an interrupt handler that
deposits units and a task that waits for one:

```rust
static COUNT: Protected<u32, InterruptLock> = Protected::new(0);
static READY: Notify<InterruptLock> = Notify::new();

// The interrupt handler
COUNT.with(|_, c| *c += units);
for _ in 0..units {
    READY.notify_one();
}

// The task
COUNT
    .async_with_barrier(|_, c| {
        if *c > 0 {
            *c -= 1;
            BarrierResult::Done(())
        } else {
            BarrierResult::Wait(READY.async_arm())
        }
    })
    .await
```

## Mutexes and condition variables

`Guarded<T, L>` holds a `T` behind the lock `L`. `lock()` returns a guard
that dereferences to the value and releases the lock when dropped. Three
aliases name the supported locks:

- **`Mutex<T>`** (`priority-inheritance`) is an `InheritanceLock`, for
  compatibility with code written without ceiling locks. It is not
  deadlock free: threads whose lock orders form a cycle can deadlock,
  and a consistent lock order excludes it. A thread that blocks on a
  held mutex raises the owner to its own priority. The boost reaches the
  immediate owner only and lasts until the owner releases its last
  inheritance lock. The idle thread and `init` raise
  `IdleThreadInheritanceLock`, and a thread holding a ceiling lock
  raises `InheritanceLockUnderCeiling`.
- **`CeilingMutex<T, CEILING>`** is a `CeilingLock`: never contended,
  never blocking.
- **`InterruptMutex<T>`** is an `InterruptLock`.

A condition variable waits on a mutex guard. `Condvar` (preempt lock,
threads only), `CeilingCondvar<CEILING>` and `InterruptCondvar` each take
the guard of any mutex, and offer `wait`, `wait_while`, `wait_until`,
`wait_while_until`, `notify_one` and `notify_all`. A wait releases the
mutex and returns holding it again. From
`scars/tests/condvar_interrupt_ceiling.rs`:

```rust
const CEILING: Priority = Priority::interrupt(1);

static MUTEX: CeilingMutex<u32, CEILING> = CeilingMutex::new(0);
static CVAR: CeilingCondvar<CEILING> = CeilingCondvar::new();

// Waiter thread
let guard = MUTEX.lock();
let deadline = Instant::now() + Duration::from_millis(100);
match CVAR.wait_while_until(guard, |value| *value == 0, deadline) {
    Ok(guard) => { /* the value is nonzero, and the mutex is held */ }
    Err(TimedOut) => { /* the deadline passed, and the mutex is released */ }
}

// Notifier thread
*MUTEX.lock() = 1;
CVAR.notify_one();
```

## Channels and other primitives

A channel is a bounded FIFO from any number of senders to one receiver.
`split()` claims it once and returns the `(Sender, Receiver)` pair; a
`Sender` clones. These need `multithreading`.

- `Channel<T, CAPACITY>` locks with the preempt lock: threads only.
- `CeilingChannel<T, CAPACITY, CEILING>` locks with a ceiling lock. With
  an interrupt ceiling, handlers at or below it use the non-blocking
  calls.

| Sender | Receiver | Blocks |
| --- | --- | --- |
| `send` | `recv` | until there is room, or an item |
| `send_until` | `recv_until` | as `send` and `recv`, up to a deadline |
| `try_send` | `try_recv` | never |

From `scars/tests/timer_set.rs`, an interrupt-level sender and a thread
receiver:

```rust
static CHANNEL: CeilingChannel<u32, CAPACITY, { Priority::interrupt(1) }> = CeilingChannel::new();
let (sender, receiver) = CHANNEL.split();

// In an interrupt-level handler: blocking is forbidden.
let _ = sender.try_send(PERIODIC);

// In a thread
assert_eq!(receiver.recv(), PERIODIC);
```

The other primitives, each in `scars::sync`:

- `Semaphore<L>`: a counting semaphore; `acquire` blocks until a
  `release`.
- `Notify<L>`: a wait queue; `notify_one` wakes the highest-priority
  waiter, `notify_all` every waiter.
- `Once` and `OnceLock<T, L>`: one-time initialization.
- `atomic`: the atomic types of `portable-atomic`. A width the core has no
  instructions for masks interrupts around each operation, and on a
  dual-core chip also takes a lock; the khal's README names its
  `portable-atomic` backend.

## Async tasks and executors

The `async` feature adds executors and tasks. A task is a future in a
`TaskPool<F, N>` or `TaskSet<(F0, F1, ...)>` cell, spawned onto one
executor, which polls it until it completes or is aborted. A task never
changes executor.

- **`ThreadExecutor`** runs on the thread that builds it.
  `block_on(task)` drives that task to completion, blocking the thread
  between poll cycles.
- **`EventHandlerExecutor<PRIO>`** runs as a software interrupt at an
  interrupt priority. Handlers at `PRIO` name it with
  `with_executor(&executor)`.
- **`ExecutorHandle`** erases the executor type and spawns from any
  context and core, for `F: Send`.
- **`LocalExecutor`** resolves the executor of the running context.

`spawn` returns a `JoinHandle`. Awaiting it yields the task's output,
`join` blocks a thread until the task finishes, and dropping it detaches
the task, which keeps running. After `scars/tests/async_task_slot_reuse.rs`:

```rust
type TaskF = impl core::future::Future<Output = u32>;
static POOL: TaskPool<TaskF, 1> = TaskPool::new();
static EXECUTOR: ThreadExecutor = ThreadExecutor::new();

// In a thread
let executor = EXECUTOR.init().build();
let result = executor.block_on(POOL.alloc().unwrap().attach(|| async move {
    Sleep::sleep(Duration::from_millis(500)).await;
    1
}));
```

An interrupt handler that wakes a task on its executor, from
`examples/stm32f4/interrupt`:

```rust
static EXTI0_EXECUTOR: EventHandlerExecutor<EXTI0_INTERRUPT_PRIO> = EventHandlerExecutor::new();

let executor = EXTI0_EXECUTOR.init().build();
let task_handle = EXTI0_POOL.alloc().unwrap().attach(|| async move {
    loop {
        // Wait for button press event from interrupt handler
        WaitForEvents::new(BUTTON_PRESSED).await;
        Sleep::sleep(Duration::from_millis(1000)).await;
    }
});
let _join_handle = executor.spawn(task_handle);

let exti0 = EXTI0_HANDLER
    .init(Interrupt::EXTI0 as u16)
    .with_executor(&executor)
    .attach(move || {
        EXTI.pr().write(|w| w.pr0().clear_bit_by_one());
        LocalExecutor::borrow().send_events(BUTTON_PRESSED);
    });
exti0.enable();
```

`scars::task` provides the futures `Sleep`, `WaitForEvents` and
`yield_now`; the combinators are the `scars::select!` and `scars::join!`
macros.

`AsyncMutex`, `AsyncCondvar` and `AsyncChannel` serve tasks on a single
executor: each binds to the executor that first uses it, and use from
another executor raises `WrongExecutor`. The synchronous channels carry
data between executors, threads and handlers.

## Rendezvous

A rendezvous is a call from one party to another: the caller hands an
argument to the callee and waits until the callee's closure returns a
value. Each side is a thread or an async task. The types are in
`scars::sync::rendezvous` and need `multithreading`; the async
operations need `async`.

A rendezvous is a `static`. `split()` claims it and returns the
`(LockedEntry, LockedAccept)` pair; a second `split` panics. Every
operation of a half takes `&mut self`, and each half moves into the one
thread or task that uses it.

| Side | In a thread, blocking without bound | In a task |
| --- | --- | --- |
| Caller | `entry(arg)` | `async_entry(arg)` |
| Callee | `accept(closure)` | `async_accept(closure)`, `async_accept_with(service)` |

Either caller operation pairs with any callee operation: a thread's
`entry` with a task's `async_accept`, a task's `async_entry` with a
thread's `accept`.

- `accept` runs `closure` at the callee's priority, with the lock
  released. The call passes no priority to the callee.
- `async_accept` runs `closure` in the executor's context, where it must
  not block. `async_accept_with` awaits `service(arg)`, so the callee
  can drive other async work before it replies.
- Dropping an `async_entry` future withdraws a call the callee has not
  taken, or discards the result of one it has; the next call waits until
  the slot is empty. Dropping an `async_accept_with` future between
  taking the argument and replying raises `RendezvousAbandoned`.

Every operation takes the rendezvous's lock in its own context, around
its access to the call slot, so the lock is one both sides' contexts may
take:

| Type | Thread side | Event-handler-executor side |
| --- | --- | --- |
| `Rendezvous<A, R>` (preempt lock) | yes | no |
| `CeilingRendezvous<A, R, CEILING>`, thread ceiling | yes | no |
| `CeilingRendezvous<A, R, CEILING>`, interrupt ceiling | yes | with the ceiling at or above the executor's priority |
| `LockedRendezvous<A, R, InterruptLock>` | yes | yes |

A task on a thread executor is on the thread side.

From `scars/tests/rendezvous.rs`, a caller thread served by a
lower-priority thread:

```rust
const CALLER_PRIORITY: Priority = Priority::thread(5);
const ACCEPTOR_PRIORITY: Priority = Priority::thread(3);
const CEILING: Priority = CALLER_PRIORITY;

static RV: CeilingRendezvous<u32, u32, CEILING> = CeilingRendezvous::new();
let (mut entry, mut accept) = RV.split();

// The caller's thread blocks until the callee returns.
let result = entry.entry(21);
assert_eq!(result, 42);

// The callee's thread
accept.accept(|arg| arg * 2);
```

From `scars/tests/rendezvous_async.rs`, a thread's blocking call served
by a task whose service awaits before it replies:

```rust
const EXECUTOR_PRIORITY: Priority = Priority::interrupt(1);
/// The task side takes the lock from interrupt context.
const CEILING: Priority = EXECUTOR_PRIORITY;

static TO_TASK: CeilingRendezvous<u32, u32, CEILING> = CeilingRendezvous::new();
let (mut thread_entry, mut task_accept) = TO_TASK.split();

// The callee's task
task_accept
    .async_accept_with(|arg| async move {
        Sleep::sleep(Duration::from_millis(5)).await;
        arg * 2
    })
    .await;

// The caller's thread blocks until the task replies.
assert_eq!(thread_entry.entry(21), 42);
```

## Time and timers

`Instant` and `Duration` count the khal's monotonic clock ticks;
`Instant::now()` reads the clock, and `scars::clock_ticks()` the raw tick
count. Every khal's clock stays correct across any length of masked
interrupts.

`EventTimer` sends events to a recipient at a deadline. `TimerSet<PRIO,
(f0, f1, ...)>` multiplexes several timers onto one kernel timer and one
event handler at `PRIO`. Each closure receives its expired deadline and
returns the next one, or `None`. From `scars/tests/timer_set.rs`:

```rust
type TimersF = impl TimerTuple;
static TIMERS: TimerSet<{ Priority::interrupt(1) }, TimersF> = TimerSet::new();

let (periodic, one_shot) = TIMERS.init().attach((
    move |deadline| {
        let run = PERIODIC_RUN.fetch_add(1, Ordering::SeqCst) + 1;
        (run < PERIODIC_RUNS).then(|| deadline + PERIOD)
    },
    move |_| None,
));

let now = Instant::now();
periodic.arm(now + PERIOD);
one_shot.arm(now + PERIOD * 2u32);
```

A `TimerHandle` arms, cancels and reports its timer (`arm`, `cancel`,
`is_armed`).

## Local storage

Each thread, interrupt handler and event handler owns a type-keyed
namespace. `LocalStorage::get::<T>()`, `with`, `with_mut`, `borrow` and
`borrow_mut` reach the entry of type `T` in the running context's
namespace. Each entry carries a borrow flag: any number of shared
borrows or one exclusive borrow, and a conflicting borrow raises
`BorrowConflict`. Linking a second entry of one type raises
`LocalStorageDuplicate`.

A builder links entries during `init` with `with_local(&CELL, init)` for
a `LocalCell<T>` or `with_const_local(&CELL)` for a `ConstLocalCell<T>`.

Handlers at one interrupt priority on one core can share a namespace
through a `StorageGroup<PRIO>`. Its `build` returns the token that each
member's `share_storage_with` takes, so the group is built before any
member joins it. A builder links its own entries or joins a group, never
both; its type enforces this. From
`scars/tests/local_storage_group.rs`:

```rust
static IO: StorageGroup<PRIORITY> = StorageGroup::new();
static TAG: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(42));

let io = IO.init().with_const_local(&TAG).build();
let executor = EXECUTOR.init().share_storage_with(io).build();
let second = SECOND_HANDLER
    .init()
    .share_storage_with(io)
    .with_executor(&executor)
    .attach(|| {
        assert_eq!(LocalStorage::get::<Tag>(), Some(Tag(42)));
    });
```

## Multi-core

The `multi-core` feature, which the RP2350's `chip-rp2350` and the
ESP32-S3's `khal-esp32s3` turn on,
runs a scheduler, an idle thread and an interrupt table on each core. A
thread, handler or lock names its core with the `CORE` const generic;
`CoreId::new(n)` for a core the target lacks fails to compile. `init`
runs on the default core and starts threads on either. From
`examples/rp2350/multicore_start`:

```rust
static STACK0: Stack<STACK_SIZE> = Stack::new();
static T0: Thread<PRIO, Core0F, { CoreId::DEFAULT }> = Thread::new("core0-ticker");
let _ = T0.init(STACK0.init()).attach(core0_body).start();

static STACK1: Stack<STACK_SIZE> = Stack::new();
static T1: Thread<PRIO, Core1F, { CoreId::new(1) }> = Thread::new("core1-blinker");
let _ = T1.init(STACK1.init()).attach(core1_body).start();
```

Events are the primitive that crosses cores: a send to a recipient on
another core is routed there. Every lock but `SpinLock` excludes its own
core alone, so a channel, condition variable or mutex serves the contexts
of one core. `CoreToken<CORE>` proves the running core and lets a lock's
`*_core` methods skip the core check.

## Faults and runtime errors

A misuse of the kernel API raises a `RuntimeError`, a processor fault a
hardware fault, and a Rust panic, such as a division by zero, a
`scars::fault::Panic` at the panic's location; none returns. The khal
reports the fault and ends the run with a non-zero exit code. The report
is a `FaultReport`: the fault, its location, and the kernel's state on
the faulting core, read through `report.kernel`: the core's masking
state, the faulting thread or handler, the locks it holds and the core's
threads.

```text
Fault at src/main.rs:65: [3.27] TimeOverflow
  core 0, threshold none, preempt lock free, interrupt lock depth 0
  in thread #3 'holder' Running, priority Thread(6) (base Thread(3)), stack 0x2002a4c0+2032 intact, peak 412
  locks held:
    nesting ceiling section, ceiling Thread(6)
    ceiling lock @0x2002a150, ceiling Thread(5)
  threads:
    #3 'holder' Running, priority Thread(6) (base Thread(3)), stack 0x2002a4c0+2032 intact, peak 412
    #2 'sleeper' Blocked, priority Thread(2) (base Thread(2)), stack 0x2002acc8+1008 intact, peak 236
    #1 '[idle]' Ready, priority Thread(0) (base Thread(0)), stack 0x2002b0d0+1008 intact, peak 168
```

For debugging locks, `track-locks` makes each thread and interrupt
handler record every nesting ceiling, preempt or interrupt lock section,
interrupt lock guard and spin lock guard it holds, in a table of eight
entries, and each scoped ceiling and inheritance lock record the call
that took it. The report lists each lock with that call. For a lock that
a mutex, `Protected`, `OnceLock`, channel, condition variable, semaphore,
`Notify` or rendezvous takes, the call is the application's call into
it, and a mutex that a condition variable wait relocks keeps the call
that locked it. A lock that an `async` method or the drop of its future
takes, such as the section of each poll of
`Protected::async_with_barrier`, shows the primitive's own line. Each
acquisition and release updates the record.

```text
  locks held:
    nesting ceiling section, ceiling Thread(6), at src/main.rs:50
    preempt lock section, at src/main.rs:52
    spin lock @0x2002a570, at src/main.rs:54
    interrupt lock, at src/main.rs:56
    ceiling lock @0x2002a150, ceiling Thread(5), at src/main.rs:47
```

A processor fault adds the khal's record of it, `report.hardware`: on
Cortex-M the registers the core stacked and the fault status registers
(CFSR, HFSR, MMFAR, BFAR), on RISC-V `mcause`, `mepc` and `mtval`, on
Xtensa `EXCCAUSE`, the faulting pc, `EXCVADDR` and `PS`. Each
switched-out thread shows the program counter it resumes at.

`set_fault_hook(hook)` routes the report to the application's
`fn(&FaultReport<'_, scars::khal::HAL>) -> !` in place of the khal's.
The hook runs in the faulting context with the core's interrupts masked.

Every fault carries a `FaultCode`: a domain naming its type
(`scars::fault::domain`) and a number naming the fault within it. A
`RuntimeError` or `KernelPanic` variant's number is its discriminant, and
the type has a constant of each variant's code:

```rust
set_fault_hook(|info| {
    if info.error.code() == RuntimeError::LOCK_NOT_OWNED {
        // ...
    }
    // ...
});
```

A fault reports as `[<domain>.<number>] <message>`. The khal ends the run
with the code's `FaultCode::exit_code`, the domain in its low byte; the
simulator's exit status is that byte. An application's own fault types
derive `Fault` in a domain from `domain::APPLICATION` (`0x80`) up.

`scars::abort()` ends the run with exit code 1.

## Execution-time accounting

`execution-time` gives each thread a CPU clock, read through
`ThreadRef::execution_time`, and each core an aggregate interrupt clock,
`interrupt_clock`. `execution-time-monitor` adds per-thread budgets: a
thread built with `ThreadBuilder::monitor` is monitored in windows of its
own CPU time, which it marks with `restart_execution_time_monitor`. CPU
before the first restart belongs to no window. When a window's CPU
reaches the budget, the budget's events are sent once for that window.

## Cargo features

| Feature | Default | Provides |
| --- | --- | --- |
| `multithreading` | yes | Threads and blocking calls. Without it the kernel runs the idle thread, interrupt handlers and event handlers. |
| `priority-inheritance` | yes | `InheritanceLock` and `Mutex`, for compatibility with code written without ceiling locks; not deadlock free. Needs `multithreading`. |
| `raii-locks` | yes | Guard-form locking: `Guarded`, `Mutex`, `CeilingMutex`, `InterruptMutex`, `Condvar`, scoped `CeilingLock` guards. Needs `multithreading`. |
| `async` | yes | Executors, tasks and the async primitives. `ThreadExecutor` also needs `multithreading`. |
| `multi-core` | no | A scheduler per core. Turned on by `chip-rp2350` and `khal-esp32s3`. |
| `execution-time` | no | Per-thread CPU clocks and the interrupt clock. Needs `multithreading`. |
| `execution-time-monitor` | no | Per-thread CPU budgets. Needs `execution-time`. |
| `tracing` | no | The kernel's trace hooks. |
| `defmt`, `display` | by khal | Fault formatting through defmt or `core::fmt`. |
| `codes` | no | Faults carry their codes and no messages; a fault reports as its code. |
| `track-locks` | no | For debugging locks: each thread and interrupt handler records the nesting ceiling, preempt and interrupt lock sections, interrupt lock guards and spin lock guards it holds, and each scoped ceiling and inheritance lock the call that took it; the fault report lists each lock with the call that took it, the call into the mutex or other primitive for a lock one takes, other than from an `async` method. Each acquisition and release updates the record. |
| `chip-*` | no | One per supported chip: `chip-stm32f051`, `chip-stm32f103`, `chip-stm32f429`, `chip-stm32f446`, `chip-stm32h743v`, `chip-stm32h753v`, `chip-rp2350`, `chip-nrf52840`. |
| `khal-*` | no | The khal of a chip family; `khal-sim`, `khal-test`, `khal-e310x`, `khal-esp32c6` and `khal-esp32s3` are selected directly. |

## Simulator and test khal

The simulator runs the kernel as a Linux x86-64 process, one pthread per
thread, with 32 virtual interrupt lines that `pend_interrupt(n)` raises.
Its examples run until stopped.

The test khal is a synchronous mock that runs the kernel's unit tests on
the host. The unit tests also run under Miri with Tree Borrows:

```text
cargo xtask test --board test
MIRIFLAGS=-Zmiri-tree-borrows cargo miri test -p scars \
    --target x86_64-unknown-linux-gnu --features khal-test --lib
```

## Building and testing

```text
cargo xtask check --board sim
cargo xtask build --board all
cargo xtask test  --board sim                   # every integration test
cargo xtask test  --board sim some_filter       # one test binary
cargo xtask test  --board all                   # every board without a probe
cargo xtask test  --board all --include-hw      # and the probe boards
cargo xtask test  --board stm32f429i-disco --flash
cargo xtask test  --board stm32f429i-disco --disable multithreading
cargo xtask bench --board sim
```

- Integration tests live in `scars/tests/`, one binary each, and report
  through `scars-test`: semihosting on QEMU, RTT on the probe boards, the
  host on the simulator.
- `test`, `run` and `flash` drive USB probes and serial ports, so they do
  not run in parallel; commands for the `sim` board do.
- A board with `ram = true` runs its tests from SRAM and leaves flash
  untouched; `--flash` runs them from flash.
- `--disable` turns features off with every feature that enables them,
  and `--enable` turns kernel features on.

## Repository layout

| Path | Contents |
| --- | --- |
| `scars/` | The kernel crate and its integration tests |
| `scars-khal/` | The khal traits |
| `scars-arch-cortex-m/`, `scars-arch-cortex-m0/`, `scars-arch-riscv/`, `scars-arch-xtensa/` | Architecture support: ARMv7-M and ARMv8-M, ARMv6-M, RV32, Xtensa LX7 |
| `khal/` | One khal crate per chip family, each with a README |
| `scars-macros/` | `#[scars::init]`, `#[scars::idle_thread_hook]`, `#[scars::configure_clocks]` and the trace attributes |
| `scars-fault/`, `scars-fault-macros/` | Fault reporting |
| `scars-test/`, `scars-bench/` | The test and benchmark frameworks |
| `boards/` | Board manifests |
| `examples/` | Example programs, by board family |
| `xtask/` | The build, test, run, flash and upload driver |

## Schedulability analysis

Response-time analysis decides, before the program runs, whether every
thread and handler meets its deadline. The worst-case response time
`R_i` of a context `i` is the least fixed point of:

```text
R_i = C_i + B_i + Σ_j ⌈R_i / T_j⌉ · C_j
```

- `C_i` is the worst-case execution time of an activation: a handler
  call, or a thread's pass from its release to its wait for the next.
- `j` ranges over the other contexts of the core at or above `i`'s
  priority, `T_j` being the minimum time between `j`'s activations.
- `B_i`, the blocking term, is the longest time `i` waits on contexts
  below its priority.

Threads and handlers share one priority scale, so a core's threads and
handlers enter one analysis. The alarm and the service call run at
`interrupt(0)`, above every thread. A thread that waits within an
activation, on anything but a `Mutex`, needs an analysis that accounts
for the suspension.

### Ceiling locks bound the blocking term

With no protocol, `B_i` has no bound in section lengths: contexts
between a lock's holder and `i` preempt the holder. Under the immediate
priority ceiling protocol the holder runs at the lock's ceiling, at or
above the priority of every context that takes it. A ceiling lock has
no wait list: the scheduler and the core's interrupt threshold hold off
every context at or below the ceiling while the section is open. So:

- a context that becomes ready is held off by at most one
  lower-priority section, before it runs, and finds every ceiling lock
  it takes free;
- `B_i = max { cs(k, r) : priority(k) < priority(i) ≤ ceiling(r) }`,
  `cs(k, r)` being the longest section of `k` under lock `r`;
- taking a ceiling lock never waits, so no context waits for a ceiling
  lock while holding another: ceiling locks do not deadlock.

A `PreemptLock` section counts as a section with its ceiling at the top
of the thread range, an `InterruptLock` section as one with its ceiling
at the top of the interrupt range, and the kernel's own sections count
the same way. A caller above a ceiling raises `CeilingBelowPriority`; a
ceiling above its highest caller adds its sections to `B_i` of the
contexts in between. A call that may block, inside a ceiling-lock
section, an interrupt lock or the preempt lock, raises
`BlockedUnderLock`, so no section includes time blocked.

### Other terms

- **Event handlers** run one at a time from the service call, in the
  order they were raised. Until one starts, it waits for every event
  handler ahead of it and every arriving hardware handler, at any
  priority; once it runs, hardware handlers above it preempt it.
- **`Mutex`**: for threads that hold one mutex at a time and do not
  block while holding it, priority inheritance bounds `B_i` by one
  section per lower thread or per mutex, whichever sum is smaller. With
  nesting, the boost lasts until the owner's last release, which extends
  the section to the owner's whole span holding mutexes. The boost also
  reaches the immediate owner alone: an owner already waiting on a
  second mutex passes no later boost on, and every thread between that
  mutex's owner and the waiter delays the waiter.
- **`SpinLock`**: the spin and the section run with interrupts masked
  and enter `B_i` of every other context on the core. The RP2350's and
  the ESP32-S3's global locks grant no order among cores, so a spin
  spans every section the other core opens before the waiter takes the
  lock.
- **Cores** are analysed apart. An event sent from another core is a
  service-call activation on the receiving core.
- **`C_i`**: `ThreadRef::wcet` (`execution-time-monitor`) reports the
  most CPU time a monitored window used. A thread's CPU clock leaves out
  its syscalls and context switches, which `C_i` includes.

## Ravenscar and Jorvik

The Ravenscar profile, standardized in Ada 2005, restricts Ada tasking to
a subset whose timing is analysable before the program runs: a fixed set
of library-level tasks that never terminate, fixed priorities dispatched
FIFO within each priority, protected objects under the immediate priority
ceiling protocol, and no blocking inside a protected action. The Jorvik
profile of Ada 2022 keeps that model and lifts some of its restrictions:
relative delays, implicit heap allocation, `Ada.Calendar`,
`Ada.Synchronous_Barriers`, more than one entry per protected object,
more than one task queued on an entry, and barriers that are pure
expressions (`Pure_Barriers` in place of `Simple_Barriers`).

SCARS provides that model to Rust programs, with no language runtime.

### The Ravenscar rules in SCARS

| Ravenscar | SCARS |
| --- | --- |
| `Task_Dispatching_Policy (FIFO_Within_Priorities)` | Fixed-priority preemptive scheduling. Threads at one priority run in arrival order, and a preempted thread resumes ahead of them. |
| `Locking_Policy (Ceiling_Locking)` | `CeilingLock` raises the holder to the ceiling at once, as do the types built on it: `CeilingMutex`, `CeilingCondvar`, `CeilingChannel`, and `Protected` and `LockedCell` over a `CeilingLock`. A caller above the ceiling raises `CeilingBelowPriority`. |
| `Detect_Blocking` | A call that may block raises `BlockedUnderLock` inside a ceiling-lock section, an interrupt lock or the preempt lock, whether or not it would block, and a condition variable's `wait_while` at each wait its condition calls for; `NotInThread` in a handler; `IdleThreadBlocked` in the idle thread, whether or not the call would block. |
| `No_Task_Allocators`, `No_Task_Hierarchy`, `No_Implicit_Heap_Allocations` | Threads, stacks and every other kernel object are statics. The kernel has no allocator. |
| `No_Task_Termination` | A thread's closure returns `!`. |
| `No_Abort_Statements` | No operation aborts a thread. |
| `No_Dynamic_Priorities` | A thread's base priority is a const generic parameter. |
| `No_Dynamic_Attachment` | A handler attaches once, from `init` or a thread, and no operation detaches it. |
| `No_Local_Protected_Objects`, `No_Protected_Type_Allocators` | Mutexes, condition variables and channels operate through `&'static self`. |
| `No_Local_Timing_Events` | `EventTimer` and `TimerSet` are statics, and their handlers run at an interrupt priority. |
| `No_Dynamic_CPU_Assignment` | A thread's or handler's core is a const generic parameter. |
| `No_Calendar` | `Instant` reads a monotonic clock. There is no calendar time. |
| `Ada.Synchronous_Task_Control`, which Ravenscar admits | Events: a thread waits for its own events, which any context sends. |

As with Ada's `Interrupt_Priority` range, interrupt priorities rank above
thread priorities, and a ceiling at an interrupt priority shares data
between threads and interrupt handlers.

### The Jorvik relaxations in SCARS

- **Relative delay.** `scars::delay` waits for a duration, and
  `scars::delay_until` until an instant.
- **Queues and barriers.** `Notify`, the condition variables and the
  channels queue any number of waiters, highest priority first, and
  one lock guards any number of conditions. A
  [`Protected`](#protected-objects) barrier is a closure over the
  protected value.
- **Heap and calendar.** SCARS keeps `No_Implicit_Heap_Allocations` and
  has no calendar.

### What Rust checks at compile time

- Priorities, ceilings and cores are const generic parameters. A thread
  at an interrupt priority, a handler or ceiling above
  `MAX_INTERRUPT_PRIORITY`, and a core the chip lacks fail to compile.
- A `LockedCell` reads and writes its value only with the key of its
  lock type, and a `Guarded` value is reached only through its guard:
  shared access to the data outside the lock does not compile.
- A thread's closure has the return type `!`, so a thread that returns
  does not compile.
- Each static is claimed once by its `init`, which gives every kernel
  object one owner without an allocator.
- A thread's or handler's closure is `Send + 'static`, so the values it
  captures may move to the context that runs it.

### Beyond the profiles

SCARS also provides mechanisms outside both profiles:

- `Mutex` (`priority-inheritance`): a blocking lock with priority
  inheritance, outside the ceiling protocol and not deadlock free, for
  compatibility with code written without ceiling locks.
- [`Rendezvous`](#rendezvous): a call from one thread or task to
  another, which waits for the callee's return value.
- Event handlers, and async executors whose tasks may be aborted.
- Execution-time budgets (`execution-time-monitor`), the role of
  `Ada.Execution_Time.Timers`, which Ravenscar excludes.
- Per-core locks: on a multi-core chip every lock but `SpinLock`
  excludes its own core alone, and events carry data between cores.

## Contributing and license

`AGENTS.md` holds the conventions for adding a board, a khal or an
example, and the documentation style.

SCARS is licensed under either of the Apache License, Version 2.0
([`LICENSE-APACHE`](https://github.com/terohuttunen/scars/blob/master/LICENSE-APACHE)) or the MIT license
([`LICENSE-MIT`](https://github.com/terohuttunen/scars/blob/master/LICENSE-MIT)), at your option.
