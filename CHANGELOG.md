# Changelog

All notable changes to the SCARS crates are documented in this file.
The crates release together under one version.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## Unreleased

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
- Per-thread CPU clocks and budgets (`execution-time`,
  `execution-time-monitor`), and the kernel's trace hooks (`tracing`).
- Kernel HALs for the SiFive E310 (on QEMU), ESP32-C6, ESP32-S3,
  nRF52840, RP2350, STM32F051, STM32F103, STM32F429, STM32F446,
  STM32H743 and STM32H753, a pthreads-based simulator on Linux, and a
  synchronous mock for unit tests, on architecture crates for ARMv6-M,
  ARMv7-M and ARMv8-M, RV32 and Xtensa LX7.
- `scars-khal`, the traits a khal implements; `scars-macros`, the
  `init`, `idle_thread_hook`, `configure_clocks` and trace attributes;
  `scars-fault` and `scars-fault-macros`, fault codes and their
  formatting through defmt or `core::fmt`.
- The crates share one version and are licensed under
  `MIT OR Apache-2.0`. Cargo rejects a build graph with two versions of
  `scars` (`links = "scars"`).
