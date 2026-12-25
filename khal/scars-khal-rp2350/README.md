# scars-khal-rp2350

The SCARS kernel HAL (KHAL) for the RP2350's two Cortex-M33 cores, built
on `scars-arch-cortex-m` and used by the `pico-2` and `fruit-jam` boards
(`chip-rp2350`, which turns on `khal-rp2350` and `multi-core` in the
`scars` crate). Each core runs its own scheduler, idle thread, interrupt
handlers and event handlers.

## Kernel resources

| Resource | Use |
| --- | --- |
| TIMER0 | The monotonic clock, 64-bit, taken out of reset through RESETS at `init` |
| TICKS `TIMER0` generator | TIMER0's `TIMER_FREQ_HZ` tick, from `clk_ref` |
| TIMER0 ALARM0, `TIMER0_IRQ_0` | Core 0's kernel alarm, at SCARS priority 0 in core 0's NVIC |
| TIMER0 ALARM1, `TIMER0_IRQ_1` | Core 1's kernel alarm, at SCARS priority 0 in core 1's NVIC |
| SIO doorbells, `SIO_IRQ_BELL` | The cross-core service call, and core 1's exit through core 0, at SCARS priority 0 in each core's NVIC. The kernel owns every doorbell bit of both cores |
| SIO inter-core FIFO | Core 1's launch handshake with the boot ROM, at `init` alone |
| PSM | Resets core 1 into the boot ROM ahead of its launch |
| PendSV | Each core's service call, at the lowest hardware priority (`0xFF`) |
| SVCall | Syscalls, at hardware priority 0, its reset value |
| BASEPRI | Each core's interrupt threshold |
| PRIMASK | Each core's local lock, and the masking `set_wakeup` holds outside its count |
| `ACTLR.EXTEXCLALL` | Set on both cores: exclusive accesses consult the global exclusive monitor (see Locks) |
| HardFault | Reported through the kernel's fault path and the fault hook, with the registers the core stacked and the fault status registers |
| MemManage, BusFault, UsageFault | Reported as HardFault is; enabled with the trap on division by zero (CCR's `DIV_0_TRP`) when the core starts its first thread. A fault before that, under PRIMASK, in a priority-0 handler or during another fault escalates to HardFault |
| SysTick, NMI, DebugMonitor | Defined by the arch crate as an endless loop; the kernel does not use SysTick |
| PSPLIM | Each core's stack limit: the low end of the running thread's stack, set ahead of its PSP at each context switch and when the core starts its first thread |
| MSPLIM | Each core's main stack limit, at the top of the 256-byte guard below its main stack, set with CCR's `STKOFHFNMIGN` when the core starts its first thread: HardFault and NMI stack into the guard past the limit |
| Image definition block | `.start_block`, the boot ROM's executable image definition |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |

`TIMER0_IRQ_0`, `TIMER0_IRQ_1` and `SIO_IRQ_BELL` are listed in
`KERNEL_INTERRUPTS`: attaching a handler to one raises
`RuntimeError::InterruptReserved`.

## Clock and alarm

TIMER0 counts at `TIMER_FREQ_HZ`, 1 MHz unless the build sets it: the
TICKS generator divides `clk_ref` (12 MHz on the default clock tree) by
`clk_ref / TIMER_FREQ_HZ`. The
counter is 64-bit in hardware; `clock_ticks` reads `TIMERAWH`, `TIMERAWL`
and `TIMERAWH` again, and repeats on a change of the high word. It wraps
after 2^64 ticks.

Each core arms its own alarm. ALARM*n* matches the low 32 bits of the
counter alone: `set_wakeup` keeps the target's high word in
`TARGET_HI[core]`, writes the low word to ALARM*n* and sets the core's
bit in `TIMER0.INTE` through the SET alias, which leaves the other core's
bit alone. The alarm interrupt compares the counter's high word with
`TARGET_HI[core]`, unsigned: below it, the handler re-arms ALARM*n* for
the next match of the low word; at or above it, the handler runs the
kernel alarm. A target the clock has reached by the end of `set_wakeup`,
its current tick included, has its interrupt pended in the NVIC.

## Interrupts and priorities

Each core's NVIC has 4 priority bits, 16 hardware levels. SCARS priority
`p` is hardware priority `15 - p`, for `p` from 0 to
`MAX_INTERRUPT_PRIORITY`, 14. Hardware priority 0 is not a SCARS
priority: BASEPRI cannot mask it.

- SCARS priority 0 is the kernel's level: the core's alarm, the doorbell
  and PendSV. A handler at interrupt priority 0 shares it.
- `Some(t)` as the threshold writes BASEPRI for hardware priority
  `15 - t`, which masks SCARS priority `t` and below, the service call,
  the alarm and the doorbell included. `None` writes 0, which masks
  nothing.
- `MAX_INTERRUPT_NUMBER` is 64, which covers the 52 IRQ lines.
- An interrupt handler is bound to the core given by its `CORE`
  parameter, whose NVIC it is enabled in.

SVCall keeps hardware priority 0, which no BASEPRI value masks: a thread
inside an interrupt-ceiling section takes its syscalls. No interrupt
line preempts a syscall's kernel work.

## Cores

`init` runs on core 0. It resets core 1 through the PSM, clears both
cores' doorbells and runs the boot ROM's launch handshake over the
inter-core FIFO: the words `0, 0, 1`, the vector table, core 1's stack
top and its entry point, each echoed back. Core 1 enables its alarm line
and the doorbell in its own NVIC and starts its scheduler; once its
scheduler is published it posts a sentinel over the FIFO, and core 0's
`init` returns. A post to the other core's deferred-work queue rings its
doorbell, and the doorbell interrupt pends that core's PendSV.

The debugger services the semihosting of core 0 alone: an exit, abort or
fault on core 1 hands the exit code to core 0 through the doorbell and
parks core 1 with interrupts disabled.

## Limitations

- **Interrupt masking and the clock.** The counter is 64-bit in
  hardware: masking interrupts for any length leaves `clock_ticks`
  correct. The kernel alarm runs once the masking ends.
- **RAM images.** probe-rs halts every core when it attaches and starts
  core 0 alone at a RAM image, and core 0's `init` waits for core 1's
  handshake without bound: the RP2350 boards run their tests from
  flash.
- **Thread stacks.** `MIN_STACK_SIZE` is 32 bytes, the basic exception
  frame `Context::init` writes below a new thread's stack pointer. Stacks
  are 8-byte aligned. A thread's stack pointer moving below the low end
  of its `Stack` raises UsageFault, with `STKOF` in CFSR, ahead of a
  write below it (`STACK_GUARD_SIZE` is `Some(0)`); `Stack` reserves no
  bytes for the check. An access below the stack through another
  register than SP goes unchecked.
- **FPU.** A thread that has used the FPU switches with an extended
  frame: the exception entry stacks s0–s15 and FPSCR lazily, and the
  context switch saves s16–s31 into the thread's context.
- **Interrupt stacks.** Each core's handlers run on its own main stack,
  1 KiB by default above a 256-byte guard (see Memory). MSP moving below
  `MSPLIM`, the guard's top, raises UsageFault with `STKOF` in CFSR, or
  HardFault where the UsageFault cannot run, which stacks into the
  guard. A fault on the main stack with `STKOF`, `MSTKERR` or `STKERR`
  in CFSR runs the kernel's fault path from the top of the core's main
  stack, the interrupted handlers' frames discarded; every other fault
  runs below its frame. An access below the limit through another
  register than SP goes unchecked.
- **Idle stack.** Each core's idle thread has its own stack of 1 KiB;
  core 0's runs `#[scars::init]`. `SCARS_IDLE_STACK_SIZE` sets the size
  in bytes.
- **Global lock.** A core waiting for the global lock spins with its
  interrupts masked; see Locks.

## Memory

`build.rs` writes `memory.x` to `OUT_DIR`: FLASH at `0x10000000`,
`SCARS_RP2350_FLASH_LENGTH` long (4 MiB by default), and RAM at
`0x20000000`, `SCARS_RP2350_RAM_LENGTH` long (512 KiB by default).

`default.lds` places the image definition block after the vector table,
within the first 4 KiB of flash that the boot ROM searches, and puts the
two main stacks at the top of RAM:

| Region | Size |
| --- | --- |
| Core 0's main stack, ending at the top of RAM | `_core0_isr_stack_size`, 1024 bytes by default, above a 256-byte guard |
| Core 1's main stack, below core 0's guard | `_core1_isr_stack_size`, 1024 bytes by default, above a 256-byte guard |

`SCARS_ISR_STACK_SIZE` in the build environment sets both sizes in
bytes, rounded up to a multiple of 16. Both are linker symbols, and a
`--defsym` in the board's rustflags overrides either. The link fails
when the two stacks and their guards overlap `.bss`, `.data` or
`.uninit`.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its
own on its link search path, defining `FLASH` and `RAM`.

## Configuration

- **Board manifest.** `features = ["chip-rp2350"]`,
  `[linker] script = "scars-khal.x"` (`default.lds`, which `build.rs`
  installs under that name on the link search path, and which includes
  `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m33"]` on
  `thumbv8m.main-none-eabihf`. A board with more flash or RAM sets
  `SCARS_RP2350_FLASH_LENGTH` or `SCARS_RP2350_RAM_LENGTH` in `[env]`;
  `fruit-jam` sets 16 MiB of flash.
- **Clock tree.** `init` first calls `_scars_configure_clocks`, before
  core 1 starts, which brings up the clock tree and returns its
  `ClockFrequencies`. The default, `configure_default_clocks`, leaves
  the clocks in the state the boot ROM hands off, `clk_sys` on the ring
  oscillator, and reports `clk_ref` as the 12 MHz crystal oscillator. A
  board with another crystal or speed replaces it with a function under
  `#[scars::configure_clocks]`, which owns CLOCKS, XOSC and the PLLs,
  runs before the kernel starts and reports the `clk_ref` it set.
- **Tick rate.** `SCARS_TIMER_FREQ_HZ` in the build environment (the
  board manifest's `[env]`, or the application's `.cargo/config.toml`)
  sets `TIMER_FREQ_HZ`; a value that is not a positive decimal number
  fails to compile. `init` raises `ClockError::TimerClock` when `clk_ref`
  is not a multiple of it, or the divider is past the TICKS generator's 9-bit `CYCLES`, 511.
- **Debug probe.** The probe-rs runner passes `--no-catch-hardfault`, so
  the kernel reports a HardFault. `fruit-jam`'s 3-pin debug connector has
  no reset line, and its runner omits `--connect-under-reset`.

## Locks

`InterruptController` provides the local lock, which masks interrupts on
the calling core alone, and `CoreController` the global lock, which
excludes the other core. The kernel's spin locks and the
`critical-section` implementation take both, so they exclude each other
across the cores.

### Local lock

`acquire_local_lock` and `release_local_lock` set and clear PRIMASK on the
calling core, counting the nesting per core (`LOCAL_LOCK_DEPTH`, indexed
by `SIO.CPUID`, through `scars_arch_cortex_m::nvic::acquire_local_lock`).
The outermost acquisition saves whether interrupts were enabled; the last
release restores that state, in whatever order the pairs close. The lock
holds off that core's interrupts and its PendSV; the other core keeps
running. The kernel's interrupt locks, spin locks and preempt-lock
release, the `critical-section` implementation and the khal's own
register updates all take it, so they share one count per core.

### Global lock

`acquire_global_lock`, `try_acquire_global_lock` and `release_global_lock`
(`src/global_lock.rs`) are one lock for the chip, re-entrant on the holding
core. They are `unsafe`: every caller holds the local lock from before its
acquisition until after the matching release, and pairs each release with
an acquisition on the same core.

- **Acquire** claims `OWNER` by compare-exchange from `UNOWNED` to the
  core's `SIO.CPUID`, spinning while the other core holds it, and counts
  the acquisition in `DEPTH`. A core that finds its own id in `OWNER`
  holds the lock already and only counts.
- **Try-acquire** claims or counts as acquire does, and returns `false`
  without spinning while the other core holds the lock.
- **Release** uncounts one acquisition; the outermost stores `UNOWNED`.

The claim is `Acquire` and the release `Release`, so the holder's accesses
are ordered between them on both cores. `OWNER` is in SRAM, where the bus
fabric's global exclusive monitor makes the M33's exclusive accesses atomic
across the cores; no SIO hardware spinlock is claimed.

### Users of the global lock

- **Kernel spin locks** (`scars::sync::SpinLock`): takes the local lock,
  then the global lock. The instance's flag detects a second acquisition
  of the same spin lock on one core.
- **`critical-section`** (registered in `src/lib.rs` by
  `scars_khal::critical_section_impl!(RP2350)`): takes the local lock,
  then the global lock; release gives both back in reverse. Sections nest
  in the local lock's count and the global lock's depth, so a kernel guard
  taken inside a section and dropped after it keeps interrupts masked
  until its own release. The restore token is `()`. The crates that share
  state between the cores through it: `defmt-rtt` (the logger, taken for
  each frame, so both cores print), `rp235x-pac` (`Peripherals::take`),
  and application code.

A core waiting for the global lock spins with its interrupts masked for as
long as the other core holds it: a spin-lock section or a defmt frame.
Every holder serializes with every other, since the lock is one for the
chip. The kernel's `execution-time` counters are
per-core seqlocks, written under the local lock alone: the accounting at
an interrupt boundary takes no global lock, and so does not wait for the
other core.

### Dependency configuration

- `cortex-m` without `critical-section-single-core`, here and in
  `scars-arch-cortex-m`: that feature registers a second, single-core
  implementation.
- `critical-section` without a restore-state feature: the token is `()`.
- `portable-atomic` with `unsafe-assume-privileged`: its 64-bit atomics,
  which the M33 has no instructions for, take a lock of its own, one of 67
  by address, with interrupts masked, which excludes the other core. A
  build that also turns on its `critical-section` feature fails to compile.

`scars/tests/cross_core_print.rs` prints from a thread on each core at the
same time.
