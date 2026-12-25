# Changelog

All notable changes to the SCARS crates are documented in this file.
The crates release together under one version.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `SCARS_IDLE_STACK_SIZE` in the build environment sets the stack size
  of each core's idle thread, in bytes. Unset, the size is the khal's
  `CoreController::DEFAULT_IDLE_THREAD_STACK_SIZE`, 1024 bytes unless
  the khal sets it.
- `SCARS_ISR_STACK_SIZE` in the build environment sets the size of each
  core's interrupt stack in bytes, rounded up to a multiple of 16, and
  on the simulator the size of each thread's signal stack. Unset, the
  size is the khal's: 4 KiB on the E310 and ESP32-C6, 8 KiB per core on
  the ESP32-S3, 1 KiB per core on the RP2350, 1 KiB on the STM32F0,
  2 KiB on the STM32F1, 4 KiB on the STM32F4, STM32H7 and nRF52840, and
  256 KiB on the simulator. A value that is not a positive decimal
  number fails the build, and a stack the RAM does not hold fails to
  link.
- `CoreController::STACK_GUARD_SIZE`, `None` unless the khal sets it:
  how the khal checks the low end of each thread stack. Under `None` the
  kernel keeps its canary; `Some(0)` is a stack limit, and `Some(n)` a
  guard of `n` bytes the khal makes inaccessible while the stack's
  thread runs, which `Stack` reserves below the stack proper. A stack
  the khal checks has no canary.
- Stack checks in the khals: an MPU guard on the STM32F4, STM32H7 and
  nRF52840 (`mpu-stack-guard` of `scars-arch-cortex-m`), 128 bytes, past
  an extended exception frame, or 32 without the FPU; a 32-byte PMP
  guard on the E310 (`pmp-stack-guard` of `scars-arch-riscv`); and the
  `PSPLIM` stack limit on the RP2350. A guarded khal aligns its stacks
  to the size of its guard.
- Interrupt stack checks in the same khals: a 256-byte MPU guard at the
  main stack's low end on the STM32F4, STM32H7 and nRF52840, `MSPLIM` on
  the RP2350 with 256 bytes below it for HardFault's frames, and a
  locked 32-byte PMP guard on the E310. Under `SCARS_MEMORY=app`, a
  `memory.x` that sets `_stack_end` places the MPU guard. A fault that
  overflowed the interrupt stack runs the kernel's fault path from the
  stack's top; every other fault runs on the stack below its frame. On
  the E310, an interrupt whose frame does not fit above the guard takes
  a store access fault at the guard.

### Changed

- `CoreController::StackAlignment` is `CoreController::StackMemory<SIZE>`,
  the khal's type of the memory of a thread stack: at least `SIZE` bytes,
  at the alignment of each stack's low end. Each arch crate exports its
  `StackMemory`. `scars-khal` drops its re-export of `aligned`, and the
  crates drop the dependency.
- The main stack of the STM32F0, STM32F1, STM32F4, STM32H7 and nRF52840
  takes the khal's size under `_stack_start` unless
  `SCARS_ISR_STACK_SIZE` sets it: 1 KiB on the STM32F0, 2 KiB on the
  STM32F1 and 4 KiB on the others. The RAM between `.uninit` and
  `_stack_end` is free for a heap at `heap_start()`. It took the RAM
  above `.uninit`.

### Removed

- `events::sender::EventSenderVTable` and the hidden
  `EventReceiver::SENDER_VTABLE`: an `EventSender` reaches its receiver
  as a `&'static dyn EventReceiver`. `EventReceiver` drops its `Sized`
  supertrait, and its `sender` requires `Self: Sized`.

### Fixed

- The STM32F4 khal clocks DMA1 in run and Sleep mode. While the idle
  thread slept in `wfi` with no AHB master clocked, the debug port's
  reads above `0x2000_4000` returned the bus's previous data word
  (ES0206 2.2.3): probe-rs read a RAM image's RTT control block as
  corrupted.

## [0.2.0] - 2026-12-01

The first release with the kernel. `scars` 0.1.0 reserves the crate
name and holds no code.

### Added

- `scars`, a fixed-priority preemptive kernel for hard real-time
  applications: threads and interrupt handlers under one priority
  model, ceiling locks under the immediate priority ceiling protocol,
  and threads, handlers, stacks, executors and task cells allocated as
  `static`s and started at runtime.
- Threads (`Thread`, `Stack`), the idle thread and its hook
  (`#[scars::idle_thread_hook]`), interrupt handlers
  (`InterruptHandler`), and event handlers (`EventHandler`,
  `EventSender`): software interrupts raised by sending them events.
- Locks: `InterruptLock`, `PreemptLock`, `CeilingLock` and `SpinLock`,
  and `InheritanceLock` with `priority-inheritance`.
- Mutexes and condition variables in guard form, with `raii-locks`:
  `Mutex`, `CeilingMutex`, `InterruptMutex`, `Condvar`,
  `CeilingCondvar` and `InterruptCondvar`.
- Protected objects (`Protected`, `PinProtected`), channels (`Channel`,
  `CeilingChannel`), `Semaphore`, `Notify`, rendezvous (`Rendezvous`,
  `CeilingRendezvous`), `Once` and `OnceLock`.
- Async tasks, with `async`: `ThreadExecutor`, `EventHandlerExecutor`,
  `TaskPool`, `TaskSet`, `LocalExecutor`, `Sleep`, `WaitForEvents`,
  `AsyncMutex`, `AsyncCondvar` and `AsyncChannel`.
- Time and timers: `Instant`, `Duration`, `EventTimer` and `TimerSet`.
- The local storage of each thread and handler (`LocalStorage`), and
  storage shared through a `StorageGroup`.
- A scheduler per core, with `multi-core`, on the RP2350 and the
  ESP32-S3.
- Faults: a `RuntimeError`, a hardware fault or a panic reports the
  kernel's state on the faulting core in a `FaultReport`, to the hook
  `set_fault_hook` installs or through the khal, and ends the run with
  a non-zero exit code. `track-locks` lists the locks held at the fault
  with the calls that took them.
- Blocking checks: a call that may block raises `BlockedUnderLock`
  from a thread holding a ceiling lock, an interrupt lock or the preempt
  lock, `IdleThreadBlocked` from the idle thread and `init`, and
  `NotInThread` from a handler, on entry to the call whether or not it
  would block. A condition variable's `wait_while` checks each wait it
  runs.
- Per-thread CPU clocks and budgets (`execution-time`,
  `execution-time-monitor`), and the kernel's trace hooks (`tracing`).
- Kernel HALs for the SiFive E310 (on QEMU), ESP32-C6, ESP32-S3,
  nRF52840, RP2350, STM32F051, STM32F103, STM32F429, STM32F446,
  STM32H743 and STM32H753, a pthreads-based simulator on Linux, and a
  synchronous mock for unit tests, on architecture crates for ARMv6-M,
  ARMv7-M and ARMv8-M, RV32 and Xtensa LX7.
- Applications build with Cargo alone: a khal installs its linker
  script on the link search path as `scars-khal.x`, and its chip's
  memory layout as `memory.x`, which an application replaces under
  `SCARS_MEMORY=app`. `SCARS_TIMER_FREQ_HZ` in the build environment
  selects the kernel timer's rate, and on the E310 and the ESP32s
  declares the rate the chip fixes.
- `scars::sync::atomic`, the atomic types of `portable-atomic`, with the
  backend the khal selects: an atomic wider than the core's instructions
  masks interrupts around each operation, and on the dual-core RP2350
  and ESP32-S3 also takes a lock. On a chip with compare-and-swap, a
  build that turns on `portable-atomic`'s `critical-section` feature
  fails to compile.
- `scars-khal`, the traits a khal implements; `scars-macros`, the
  `init`, `idle_thread_hook`, `configure_clocks` and trace attributes;
  `scars-fault` and `scars-fault-macros`, fault codes and their
  formatting through defmt or `core::fmt`.
- The crates share one version and are licensed under
  `MIT OR Apache-2.0`. Cargo rejects a build graph with two versions of
  `scars` (`links = "scars"`).

[Unreleased]: https://github.com/terohuttunen/scars/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/terohuttunen/scars/releases/tag/v0.2.0
