# AGENTS.md

## Overview

SCARS is a Real-Time Operating System (RTOS) designed for hard real-time applications.
It provides fixed priority preemptive scheduling with a built-in async executor,
supporting RISC-V, ARM Cortex-M, and a pthreads-based simulator.

## Build and Test Commands

All build/test/run/flash commands go through the workspace `xtask` crate.
Boards are declared as TOML manifests under `boards/`, each binding a target
triple, scars features, linker script, env, and runner. `xtask` projects
those into per-invocation cargo environment variables, so a single triple
can host multiple boards. A `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS` in
the environment applies with the board's flags: xtask appends the board's
to it.

The 'cargo xtask' 'test', 'run', and 'flash' commands may control USB devices (debug
probes, serial ports) and may flash hardware. They are not thread-safe, and
should not be run in parallel. Only commands using the 'sim' board can be run
in parallel with other commands.

```bash
# List configured boards
cargo xtask boards

# Check / build a single board (or `all`)
cargo xtask check --board sim
cargo xtask build --board e310x-qemu
cargo xtask build --board all

# Run integration tests (probe-rs boards skipped under `all` unless --include-hw)
cargo xtask test --board sim
cargo xtask test --board e310x-qemu
cargo xtask test --board sim some_filter
cargo xtask test --board stm32f429i-disco --flash   # a `ram` board, from flash

# Turn package features off, with every feature that enables one of them
# (`check`, `build`, `test`, `bench`); the rest go to cargo explicitly
# with the package defaults off
cargo xtask test --board stm32f429i-disco --disable multithreading
cargo xtask build --board sim --disable multithreading,async

# Turn package features on for the kernel crate (`check`, `build`,
# `test`, `bench`); a feature that enables a disabled one fails
cargo xtask check --board sim --enable tracing

# Run / flash an example
cargo xtask run   --board stm32f429i-disco --example interrupt
cargo xtask flash --board stm32f429i-disco --example interrupt

# Package every published crate and build each package, uploading
# nothing; publish them to crates.io; resume a publish at a crate
cargo xtask publish --dry-run
cargo xtask publish
cargo xtask publish --from scars-khal-stm32f4
```

Direct `cargo build/test --target=…` at the repo root is **not** supported:
the linker script and runner now live in board manifests, not
`.cargo/config.toml`. Always go through `cargo xtask`.

### Hardware test requirements

Boards with `test_runner = "probe-rs"` need **probe-rs 0.30 or newer**.
Earlier versions print the firmware's semihosting exit but always exit
zero themselves, so `cargo xtask test` reports success for a test that
failed. 0.30 added "allow errors reported by the firmware to affect the
CLI exit code"; below it, a red hardware run reads as green.

probe-rs 0.30 also requires **CMSIS-DAP firmware 2.2.0 or newer** on the
debug probe, and refuses to open an older one. On a Raspberry Pi Debug
Probe, BOOTSEL is inside the enclosure (pinch to release the top cover);
hold it while plugging in USB and copy `debugprobe.uf2` onto the volume
that mounts.

The kernel side of that exit code is `on_exit` in the arch crates: a
non-zero code reports `ADP_Stopped_RunTimeErrorUnknown`, because ARM
reserves `ADP_Stopped_ApplicationExit` for a run that ended without
error and a host classifies by that reason. QEMU is the exception --
it reads the subcode instead, so `e310x-qemu` propagates either way.

The Cortex-M boards' probe-rs runners pass `--no-catch-hardfault`.
probe-rs otherwise halts the core at the HardFault vector, ahead of the
kernel's report of the fault through the fault hook and `on_fault`.

A 3-pin debug connector carries SWCLK, GND and SWDIO only, with no RESET
line, so `--connect-under-reset` cannot work over one. `fruit-jam` omits
it; `pico-2` still passes it, untested.

### RAM images

A board with `ram = true` runs its tests from RAM. `xtask test` builds
them with `SCARS_MEMORY=ram`, under `target/ram` apart from the flash
build, which selects the khal's layout of an image in SRAM: code at the
bottom, data, bss and the ISR stack above it. probe-rs loads such an
image into SRAM and starts it from its vector table there, leaving flash
untouched. A test whose image does not fit the layout fails to link;
xtask runs it from flash instead, after the ones that fit. `--flash`
runs every test from flash.

probe-rs halts every core when it attaches and starts core 0 alone at a
RAM image, so a khal that starts another core itself cannot run from
RAM: the RP2350's core 1 stays halted, and core 0 waits for its
boot-ROM handshake without bound. The RP2350 boards run from flash.

### Xtensa toolchain

The `esp32s3` board builds with Espressif's Rust toolchain, `esp`, 1.100
or newer (`espup install`): upstream Rust has no Xtensa backend. The
board's `[env]` selects it (`RUSTUP_TOOLCHAIN=esp`), builds `core` for
the target (`CARGO_UNSTABLE_BUILD_STD`), and builds tests with the
profile's `panic = "abort"` (`CARGO_UNSTABLE_PANIC_ABORT_TESTS`), without
which a test links a second `core`. `rust-lld` links.

### Bootloader-loaded boards

`cube-orange` has no debug probe. Its runner is `cargo xtask upload`,
which drives the Cube's resident ArduPilot bootloader over the USB
CDC-ACM port with the PX4 serial protocol: sync, identify, chip erase,
`PROG_MULTI` in 252-byte chunks, CRC verify, reboot. `--usb VID:PID`
selects the port through sysfs, `--board-id` is the board type the
bootloader must report, `--base` the application load address the ELF
must be linked at; `--identify` prints the bootloader's report and
exits. The tty is `root:dialout`; open it (`sudo chmod a+rw
/dev/ttyACM0`) or join the group before uploading.

The bootloader enumerates for five seconds after power-up and then
boots the application. An application without a USB stack never
re-enters it, so a power cycle (USB replug) precedes each upload; the
uploader polls for the window for `--wait` seconds. Under Qubes the
re-enumeration can drop the USB passthrough; re-attach the device
before the upload.

The bootloader owns the first 128 KB of flash. The board manifest's
`[env]` overrides (`SCARS_STM32H7_FLASH_ORIGIN`, `_LENGTH`) link the
image behind it. The khal's `__pre_init` and `init` return the core to
its reset state (CONTROL, MPU, SysTick, NVIC, system handler
priorities, BASEPRI/PRIMASK), the RCC to the khal's clock tree on HSI,
and the Sleep-mode peripheral clock enables (`RCC_*LPENR`) to their
reset values: the bootloader's ChibiOS clears those with the run-mode
enables, which stops the kernel timer at the first idle `wfi`. The PAC's `.reset()`
cannot restore them, since its SVD declares 0 as their reset value.

The Cube's FMU LED is PE12, open-drain, active-low; the bootloader
flickers it during its window. `examples/cube-orange/blinky` drives it
from a thread.

`test_runner = "none"`: without a probe there is no RTT or semihosting
channel, so `test` and `bench` skip the board.

### Adding a board

1. Drop a `boards/<name>.toml` next to the existing ones; mirror the closest
   sibling.
2. If the board needs a new KHAL crate, add it under `khal/` and wire the
   `khal-<name>` feature in `scars/Cargo.toml`. Its `README.md` names the
   hardware the kernel takes (timers, interrupt lines, exceptions,
   registers, memory), the limits the khal sets (how long interrupts may
   stay masked with the clock still correct, priority levels, stacks),
   and its configuration (manifest features, `[env]` variables, linker
   script, clock tree). Every khal crate carries one.
3. The board's manifest `name` must match its filename.
4. Each khal crate selects its own `portable-atomic` backend by declaring
   `portable-atomic` in its `Cargo.toml`. A target without compare-and-swap
   (ARMv6-M) takes `critical-section`, under the khal's
   `critical_section_impl!`. A target with it takes `fallback` with
   `unsafe-assume-single-core`, or with `unsafe-assume-privileged` on a
   multi-core chip: the atomics wider than its instructions mask interrupts
   around each operation, and on a multi-core chip take a lock of their
   own. Neither combines with `critical-section`. `scars` keeps a bare dep;
   Cargo unifies the khal's choice into the kernel and the application.
   The khal builds on its own, as docs.rs builds it, with its declared
   features alone.
5. A board with little RAM sizes the tests' thread stacks through
   `SCARS_TEST_STACK_SMALL`, `_MEDIUM` and `_LARGE` in its `[env]` (see
   `scars_test::stack`). A board whose flash does not hold the lib unit
   tests sets `lib_tests = false`; `xtask test` then runs its integration
   tests alone.
6. A khal whose chip has SRAM for a test image gives its `build.rs` a
   layout of that image, selected under `SCARS_MEMORY=ram`: FLASH, the
   code, at the bottom of SRAM and RAM above it. The STM32F4 and nRF52840
   khals ship it as `memory-<chip>-ram.x`; the STM32H7 khal generates it.
   A board on such a khal sets `ram = true` (see RAM images).
7. A khal's `build.rs` installs its linker script as `scars-khal.x` and
   its memory layout as `memory.x` in `OUT_DIR`, on the link search path;
   the board manifest names the script, `[linker] script = "scars-khal.x"`.
   It also installs `scars-isr-stack.x`, which the script includes: the
   size of each core's interrupt stack from `SCARS_ISR_STACK_SIZE`,
   rounded up to a multiple of 16, or the khal's default. A khal that
   guards its interrupt stack places the guard below those bytes. A
   Cortex-M khal whose guard lies at `_stack_end` includes the script
   ahead of cortex-m-rt's `link.x`, whose `PROVIDE` of `_stack_end` it
   takes precedence over, so a `memory.x` that sets `_stack_end` places
   the guard; `scars-isr-stack-check.x` behind `link.x` checks the
   result, since the linker checks an `ASSERT` against the values its
   place in the script sees. A check that a stack overlaps the statics
   reports that it `will not fit in region`, which `xtask` reads as an
   image too large for a RAM layout.
   Under `SCARS_MEMORY=app` it installs no `memory.x`, and removes one an
   earlier run installed: the application provides its own.
8. A khal lists in `InterruptController::KERNEL_INTERRUPTS` every
   interrupt number it dispatches to the kernel itself: the alarm's line,
   a cross-core doorbell. Attaching a handler to one raises
   `RuntimeError::InterruptReserved`.

### Adding an example

Examples live under `examples/<board-family>/<slug>/`. The crate's
`package.name` **must equal the directory name** — `xtask run --board X
--example <slug>` resolves the slug to that crate. To avoid stale state, also
ensure `examples_dir` in the relevant `boards/<name>.toml` points at the right
family directory.
An example sets `publish = false` in its `[package]`.

## Architecture

### Core Components

**Kernel (`scars/src/kernel/`)**
- `scheduler.rs`: Fixed priority preemptive scheduler implementation
- `scheduler/timers.rs`: Kernel timer queue; `EventTimer` delivers events at a deadline
- `idle.rs`: Idle thread implementation
- `atomic_queue.rs`: Lock-free atomic queue implementation

**Synchronization (`scars/src/sync/`)**
- `mutex.rs`: Guard-form mutexes over `Guarded`: `Mutex` (priority inheritance,
  `priority-inheritance`), `CeilingMutex` (immediate priority ceiling) and
  `InterruptMutex` (interrupt lock)
- `channel.rs`: Bounded channels for inter-thread communication
- `condvar.rs`: Condition variables waiting on a mutex guard: `Condvar` (preempt
  lock), `CeilingCondvar` and `InterruptCondvar`

**Tasks (`scars/src/task/`)**
- `task_pool.rs`: `TaskPool<F, N>`, static cells for `N` tasks of one future type
- `task_set.rs`: `TaskSet<(F0, …)>`, one cell per element of a tuple of future types,
  claimed by type or by index
- `executor.rs`, `thread_executor.rs`, `event_handler_executor.rs`: The executors;
  `ThreadExecutor` is a static claimed by its polling thread (`init().build()`)
- `LocalExecutor` resolves the running context's executor from its control block: a
  thread's claimed `ThreadExecutor`, an `EventHandlerExecutor` in its own handler (and
  so its tasks), and for an interrupt handler, event handler or timer set the event
  handler executor its builder's `with_executor` named, typed to the same priority
  and core

**Timers (`scars/src/timer.rs`)**
- `TimerSet<PRIO, (f0, …)>`: One timer per closure, multiplexed onto one `EventTimer`
  and one event handler; a closure returns its next deadline. `init()` returns a
  builder like the handlers'; `attach(fns)` returns the `TimerHandle`s

**Tuple impls (`scars/src/tuple.rs`)**
- `for_each_arity!`: Drives a trait's impls for every tuple arity from one impl macro

**Local storage (`scars/src/local/`)**
- `LocalStorage`: Type-keyed namespace of the running context (thread, interrupt
  handler, event handler); entries carry a borrow flag (shared or exclusive borrows)
- Storage groups: A `StorageGroup` static is built first (`init()` returns its builder,
  whose `with_local` / `with_const_local` link the group's cells, and `build()` returns
  the `SharedStorage` token); a builder's `share_storage_with(token)` then joins it, and
  the context resolves every entry through the group's list. No builder links into a
  group after `build`. Storage carries data only: joining a group does not name an
  executor
- Every builder (thread, interrupt, event handler, executor, timer set) links cells
  into its namespace during `init` with `with_local` / `with_const_local`; the
  interrupt handler, event handler, event handler executor and timer set builders
  link cells or join a group, never both, which the builder's storage state
  (`Unlinked`, `Linked`, `Joined`) enforces

**Threading (`scars/src/thread/`)**
- Thread lifecycle management with static allocation
- Priority inheritance and ceiling protocols
- Stack management and context switching

**Time Management (`scars/src/time.rs`)**
- Monotonic time tracking
- Delay and timeout functionality
- Alarm clock integration

**Event System (`scars/src/events.rs`)**
- Event flags for synchronization
- Atomic event set operations

### Hardware Abstraction Layer (KHAL)

The system uses trait-based HAL with the following key traits in `scars-khal/src/`:
- `InterruptController`: Manages interrupts and priority thresholds
- `AlarmClockController`: Provides monotonic timing and wakeup
- `CoreController`: Cores, the first thread's start, service calls, syscalls, the
  current thread context, the global lock, and the idle, exit and fault entry points
- `ContextInfo`: Thread context management
- `HardwareAbstractionLayer`: The platform's name, over the three controllers

Platform implementations:
- `khal/scars-khal-e310x/`: RISC-V E310x (`e310x-qemu`)
- `khal/scars-khal-esp32c6/`: ESP32-C6
- `khal/scars-khal-esp32s3/`: ESP32-S3, both cores
- `khal/scars-khal-nrf52840/`: nRF52840
- `khal/scars-khal-stm32f0/`: STM32F0
- `khal/scars-khal-stm32f1/`: STM32F1
- `khal/scars-khal-stm32f4/`: STM32F4
- `khal/scars-khal-stm32h7/`: STM32H7
- `khal/scars-khal-rp2350/`: RP2350, both cores
- `khal/scars-khal-sim/`: Pthreads-based simulator
- `khal/scars-khal-test/`: Synchronous mock for the kernel's unit tests

Architecture crates the khals build on:
- `scars-arch-cortex-m/`: ARMv7-M and ARMv8-M
- `scars-arch-cortex-m0/`: ARMv6-M
- `scars-arch-riscv/`: RV32
- `scars-arch-xtensa/`: Xtensa LX7, windowed registers

### Threads and Interrupt Handlers

**Thread Definition** (builder pattern):
```rust
type MyThreadF = impl ThreadFn;

#[scars::init]
#[define_opaque(MyThreadF)]
fn init() {
    static STACK: Stack<1024> = Stack::new();
    static MY_THREAD: Thread<{ Priority::thread(5) }, MyThreadF> = Thread::new("MyThread");
    let _ = MY_THREAD
        .init(STACK.init())
        .attach(|| loop {
            // Thread code
        })
        .start();
}
```

**Interrupt Handler** (builder pattern):
```rust
type MyHandlerF = impl InterruptHandlerFn;

#[scars::init]
#[define_opaque(MyHandlerF)]
fn init() {
    static HANDLER: InterruptHandler<{ Priority::interrupt(1) }, MyHandlerF> =
        InterruptHandler::new();
    let handler = HANDLER
        .init(Interrupt::EXTI0 as u16) // board-specific IRQ number
        .attach(|| {
            // Handler code
        });
    handler.enable();
}
```

### Testing Framework

SCARS uses a custom test framework (`scars-test`) designed for embedded environments:
- Supports multiple output backends (semihosting, RTT, std)
- Integration test macro for easy test setup
- Hardware-in-the-loop testing support

#### Writing Unit Tests

**Test Module Structure**:
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::Ordering;

    #[test_case]
    fn test_example() {
        // Test implementation
        assert_eq!(value, expected);
    }
}
```

**Key Differences from Standard Rust Tests**:
- Use `#[test_case]` instead of `#[test]`
- Place tests in `#[cfg(test)]` modules within source files
- Available assertions: `assert!()`, `assert_eq!()`, `assert_ne!()`
- No `std` library - use `core` for basic functionality
- No `format!()` macro - avoid string formatting in tests

**Running Unit Tests**:

Unit tests run on the `test` board, whose khal is a synchronous mock with
no defmt (see `khal/scars-khal-test/README.md`). Its manifest sets
`lib_only`, so the command runs the crate's unit tests and not the
thread-driven integration tests.

```bash
cargo xtask test --board test
```

The custom `#[test_case]` runner takes no name filter: a filter argument
selects an integration test binary (`--test NAME`) and is dropped for a
`lib_only` board, so the unit tests always run as a whole.

Going through the `sim` board instead links defmt, which a bare
`cargo test --lib` cannot satisfy (`undefined symbol: _defmt_timestamp`).

**Running Unit Tests Under Miri**:

The same tests run under Miri, which catches aliasing and provenance
errors the assertions cannot. This does not go through `xtask`, since
`cargo miri` builds the dependency graph itself:

```bash
MIRIFLAGS=-Zmiri-tree-borrows cargo miri test -p scars \
    --target x86_64-unknown-linux-gnu --features khal-test --lib
```

Tree Borrows is required. Stacked Borrows rejects the intrusive
`container_of` that the queues and lists use to reach an item from its
node, because the node pointer's provenance does not cover the item.

`scars/src/lib.rs` exports `miri_start` under `#[cfg(all(test, miri))]`,
since the harness is `no_main` and boots through the HAL's `main` symbol.

**Example Unit Test**:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn test_constructor() {
        let item = MyStruct::new();
        assert_eq!(item.value(), 0);
        assert!(!item.is_active());
    }

    #[test_case]
    fn test_atomic_operations() {
        let atomic_val = AtomicU32::new(0);
        let prev = atomic_val.fetch_or(0x01, Ordering::SeqCst);
        assert_eq!(prev, 0);
        assert_eq!(atomic_val.load(Ordering::SeqCst), 0x01);
    }
}
```

## Development Notes

- Requires nightly Rust (see `rust-toolchain` file)
- Uses `#![no_std]` - avoid std library dependencies
- Test thread stacks: a test takes its sizes from the `scars_test::stack` tiers (`SMALL`,
  `MEDIUM`, `LARGE`) and defines none of its own; a board tunes the tiers in its manifest
- All priority ceiling protocol based synchronization primitives require const generic priority ceiling parameter
- Avoid monomorphization of generic functions. Generic code should be used for ergonomics in the
  interface, but the underlying implementation should not generate new code for each instantiation.

## Versioning

The workspace's crates release in lockstep under one version, set in
`[workspace.package]` of the root `Cargo.toml`. Every crate inherits
it (`version.workspace = true`) with the shared `authors`, `edition`,
`license` and `repository`. A crate depends on another workspace crate
through its entry in `[workspace.dependencies]`, which carries the
version and the path (`scars-khal.workspace = true`). The entry of
an unpublished crate carries its path alone, so `cargo publish`
strips a dev-dependency on it, and no published crate takes one as a
regular dependency. `scars-macros`
and `scars-fault-macros` are pinned to the exact version (`=0.2.0`),
since their expansions name items of the crates of the same release.
A new crate inherits the shared fields and gets its own entry in
`[workspace.dependencies]`. `scars-test`, `scars-bench`, the examples
and `xtask` set `publish = false`; the examples and `xtask` keep their
own versions.
`scars` sets `links = "scars"`, so Cargo rejects a build graph with
two versions of the kernel.

While the major version is 0, a release that breaks the public API of
any crate raises the minor version; every other release raises the
patch version. A version bump edits `[workspace.package]` and every
versioned entry of `[workspace.dependencies]`. `CHANGELOG.md` collects the
changes under `## Unreleased` until a release replaces that heading
with its version and date.

`cargo xtask publish` uploads the published crates in dependency
order, so `cargo publish` of each resolves the crates ahead of it from
crates.io. Each crate builds with the target and features of its
`[package.metadata.docs.rs]`, the host without a target, and with the
toolchain the `[env]` of the boards on that target selects
(`RUSTUP_TOOLCHAIN`, `CARGO_UNSTABLE_*`). A published crate that builds
for one target, or only with a feature, names them there. `--dry-run`
packages every crate in one `cargo package` and builds each package
against the others' packages, uploading nothing; it names every crate
whose package fails to build. A publish stops at the first crate that
fails, and `--from <crate>` resumes it there.

## Documentation Style

Comments state the contract the type system cannot: execution context,
blocking, priority effects, locking, memory ordering, and bounds. Each
sentence is a contract, an invariant, or a mechanism.

### Required comments

- **Module header (`//!`)**: what the module provides, the invariants it
  maintains across its items, and the execution contexts it serves
  (thread, interrupt handler, idle and `init`, any core).
- **Public items (`///`)**: the contract, covering where applicable:
  effect; calling context (thread only, interrupt-safe, any context,
  forbidden from idle and `init`); blocking behavior (never, until a
  condition, bounded by a deadline); priority effects (ceiling raised,
  threshold changed, preemption disabled); `RuntimeError` variants raised
  and the misuse that raises each; execution bound when it is not O(1),
  in terms of what (waiters, queue length). O(1) goes unstated.
- **`# Safety` on every `unsafe fn`**: the preconditions the caller
  upholds, each checkable: pointer validity, claim or lock held, `'static`
  or pinning, exclusive access.
- **`// SAFETY:` on every `unsafe` block**: why the preconditions hold at
  this call site. The argument, not a restatement of the contract.
- **Fields of kernel structs**: meaning, the lock or state that protects
  the field, its writers, valid values. A state word lists its
  transitions: from, to, and the operation that moves it.
- **Memory ordering**: every non-`Relaxed` operation names the operation
  it pairs with. A `Relaxed` operation on shared state states why it
  suffices.
- **Lock sites**: the racing operation the lock is held against, by name.
- **Architecture boundaries** (inline asm, vector tables, context switch):
  register and stack layout assumptions, exception state, and the
  hardware guarantees relied on.

### Voice

Present tense, declarative, terse. Technical register throughout.

Excluded:

- Rationale against alternatives or past designs: "rather than X",
  "instead of", "no longer", "no X, no Y".
- Restating a visibility modifier or `#[cfg]` gate in prose.
- Positional references: "above", "below", "the loop earlier". Name the
  function or relationship.
- Sequencing as narrative: "first", "then". State the invariant that
  forces the order.
- Metaphors, analogies, comparisons to other code ("identical to X").
- Dismissive asides: "harmless", "no-op for the other cases".
- Meta-commentary on the design: "the only X", "what makes this
  race-free".
- Explaining a property visible in the signature.
- Naming a higher-level abstraction from a lower-level module; describe
  the mechanism at the module's own layer.

Use the exact feature name when a configuration must be mentioned
("without `multithreading`", since the idle thread is still a thread).
