# scars-khal-esp32s3

The SCARS kernel HAL (KHAL) for the ESP32-S3's two Xtensa LX7 cores, the
PRO CPU, core 0, and the APP CPU, core 1, each under its own scheduler,
built on `scars-arch-xtensa`. The `esp32s3` board runs it (`khal-esp32s3`
in the `scars` crate, which enables `multi-core`).

## Kernel resources

| Resource | Use |
| --- | --- |
| SYSTIMER counter unit 0 | The monotonic clock of both cores, 52-bit |
| SYSTIMER comparators 0 and 1 | The kernel alarms of cores 0 and 1, in target (one-shot) mode on unit 0 |
| `FROM_CPU_INTR2` and `FROM_CPU_INTR3` | The doorbells of cores 0 and 1, which the other core rings for a service call |
| CPU line 0 (`KERNEL_LINE`) | Level 1, on each core fed by its alarm (`SYSTIMER_TARGET0_INT` or `SYSTIMER_TARGET1_INT`) and its doorbell through the interrupt matrix. The four sources are listed in `KERNEL_INTERRUPTS`: attaching a handler to one raises `RuntimeError::InterruptReserved` |
| CPU lines 1, 19 and 23 (`PRIORITY_LINES`) | Levels 1, 2 and 3: the lines of interrupt priorities 0, 1 and 2 |
| CPU line 7 | The level-1 software interrupt, which delivers a thread's request of the service call |
| CPU line 16 | Internal; the matrix routes a disabled source there, which disconnects it |
| Interrupt matrix | Routes peripheral sources to CPU lines |
| `PS.INTLEVEL` | The interrupt threshold, the local lock, and the masking `set_wakeup` holds outside its count |
| `THREADPTR` | The running thread's frame; zero inside a trap and before the first thread |
| `VECBASE` | `_scars_vector_table` in `scars-arch-xtensa`, at the start of `.iram_text` |
| `CPENABLE` | The FPU, enabled at entry; every trap frame saves its registers |
| ISR stacks | 8 KiB per core at the bottom of `.bss`, for traps from a thread, the traps that nest in them, and the core's startup |
| Global lock | `OWNER`, claimed by compare-exchange (`S32C1I`) in internal SRAM, re-entrant on the holding core |
| Watchdogs | Turned off by the first instructions of `_start`: the RTC watchdog and both timer-group watchdogs disabled, the super watchdog fed by hardware |
| Caches | Configured by `_start` through the ROM: a 16 KiB instruction cache in the lower half of internal SRAM 0, a 32 KiB data cache at the top of internal SRAM 2, 8 ways and 32-byte lines each |
| App descriptor | `esp_app_desc`, the descriptor the second-stage bootloader checks |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |
| Semihosting | Exit codes, while a debugger is attached |

`portable-atomic` takes `unsafe-assume-privileged`: its 64-bit atomics,
which the LX7 has no instructions for, take a lock of its own, one of
67 by address, with interrupts masked, which excludes the other core. A
build that also turns on its `critical-section` feature fails to compile.

The service call is work, not an interrupt of its own: it runs as the
outermost trap returns to a thread at INTLEVEL 0. A thread that requests
it pends the software interrupt, which traps once the thread's INTLEVEL
drops to 0. A request for the other core rings that core's doorbell,
whose trap requests the service call there. The CCOMPARE timers of the
cores are not used.

## Cores

Core 0's `init` sets up its own interrupts and launches core 1: it
stores `_start_core1` as the ROM's APP CPU boot address with
`ets_set_appcpu_boot_addr` and releases core 1 from software stall,
clock gating and reset. Core 1 enters `_start_core1` from the ROM, from
flash, with the instruction cache core 0 configured; it clears the boot
address, sets up its own interrupts and starts its kernel. Its
`start_first_thread` reports it alive, and core 0's `init`, which waits
for that, then starts core 0's kernel: cross-core operations target a
published scheduler.

The debugger services the semihosting of core 0 alone. An exit, abort
or fault on core 1 hands its code to core 0 through core 0's doorbell,
and core 1 parks; core 0's doorbell trap exits with the code.

## Clock and alarm

SYSTIMER unit 0 counts at `TIMER_FREQ_HZ`, the `SCARS_TIMER_FREQ_HZ` the
build sets, 16 MHz: the crystal's 40 MHz divided by 2.5. It counts on
while a core is stalled. `clock_ticks` latches the counter, waits for
the latch, reads the two halves and the low half again, and repeats on a
change of the low half, which a latch the other core triggers between
the reads also makes. The counter is 52-bit and wraps after 2^52 ticks,
about 8.9 years.

`set_wakeup` loads the calling core's comparator, and holds a target past
the counter's last tick, `2^52 - 1`, at that tick. It stops the
comparator, clears its raised alarm, loads the target and starts it
again, under `SYSTIMER_LOCK`: `SYSTIMER_CONF` holds both cores'
comparator enables. The alarm is level-triggered; its trap clears it at
the SYSTIMER and requests the kernel alarm, which runs with the service
call.

## Interrupts and priorities

A SCARS interrupt number is a peripheral interrupt source, 0 to 98. The
CPU lines' levels are fixed in the core, so each interrupt priority has
a line of its own, and the matrix routes an enabled source to its
priority's line, on the core that enables it: each core has its own map
registers. Each core's startup disconnects every source and enables the
kernel's lines alone, which drops the boot ROM's mappings.

SCARS priority `p` runs at Xtensa level `p + 1`, for `p` from 0 to
`MAX_INTERRUPT_PRIORITY`, 2. Levels 4 and 5 sit above EXCMLEVEL, 3,
where a handler cannot take the window exceptions windowed code needs.

- SCARS priority 0 is the kernel's level: the alarm and the service
  call. A source at interrupt priority 0 shares level 1 with them.
- `Some(t)` as the threshold is INTLEVEL `t + 1`, which masks SCARS
  priority `t` and below, the alarm and the service call included.
  `None` is INTLEVEL 0. A thread that drops its threshold to `None` takes
  a requested service call.
- The local lock raises INTLEVEL to 5. A threshold set while the lock is
  held is stored for the lock's last release, which restores it.
- A trap runs its handler at its own level, which masks its priority and
  every lower one. The dispatch of a priority's line picks the lowest
  source routed there that asserts its interrupt; `claim_interrupt`
  returns it. A trap that interrupts a handler is saved on the
  interrupted stack.
- A syscall runs at its caller's INTLEVEL: interrupts above the caller's
  threshold preempt it.

PS, with INTLEVEL, is part of every trap frame, so each thread and
handler resumes at its own threshold.

## Limitations

- **Interrupt masking and the clock.** The counter counts in hardware:
  masking interrupts for any length leaves `clock_ticks` correct. The
  kernel alarm runs once the masking ends.
- **Clock range.** After 2^52 ticks, about 8.9 years of uptime,
  `Instant::now()` returns to 0.
- **System clock.** `init` leaves the CPU clock as the bootloader set
  it.
- **Exit.** With no debugger attached, an exit, abort or fault parks the
  core with interrupts masked, where the next debugger connection finds
  it.
- **Thread stacks.** `MIN_STACK_SIZE` is 0: `Context::init` writes the
  initial state into the context and nothing to the stack. A trap spills
  the thread's register windows to its stack, which windowed frames grow
  by up to 48 bytes each. Stacks are 16-byte aligned.
- **Interrupt stacks.** Each core's ISR stack is 8 KiB, with no overflow
  check. `SCARS_ISR_STACK_SIZE` sets each core's size in bytes, rounded
  up to a multiple of 16.
- **Idle stack.** Each core's idle thread has its own stack of 1 KiB;
  core 0's runs `#[scars::init]`. `SCARS_IDLE_STACK_SIZE` sets the size
  in bytes.
- **Code size.** `.text` and its literals share one flash-mapped
  segment, and every `l32r` reaches back at most 256 KiB to its literal.

## Memory

| Region | Origin | Length | Holds |
| --- | --- | --- | --- |
| `drom` | `0x3C000020` | `0x3FFFE0` | `.rodata`, read through the data cache |
| `irom` | `0x42000000` | `0x400000` | `.text` and its literals, executed in place through the instruction cache |
| `iram` | `0x40374000` | `0x4000` | `.iram_text`: the vector table, the trap entry and exit (`.scars_vectors`, `.scars_trap`), `_start`, and their literals |
| `dram` | `0x3FC88000` | `0x65710` | `.data`, `.bss` with the ISR stacks, and the RTT buffer |

The second-stage bootloader takes an image of two flash-mapped segments:
`.rodata`, with the app descriptor at its start, at image offset `0x20`,
and `.text`. The instruction and data cache buses share the flash MMU's
entries, so `.text` starts on the first 64 KiB page past those `.rodata`
maps. The bootloader copies `.iram_text` and `.data` into SRAM, below
the SRAM it runs from, `0x3FCDB700`, which the linker script asserts; the
startup code zeroes `.bss`. `dram` ends where the ROM's data and stack
begin.

The bootloader runs from SRAM and leaves the instruction cache
unconfigured: a fetch from `irom` returns zeros, an illegal instruction,
until `rom_config_instruction_cache_mode` runs. `_start` runs from `iram`
for that reason, and calls into flash once the caches are configured.
The vectors and the trap entry and exit, which every interrupt and window
exception runs, sit in `iram` too: their fetches take no cache miss. The
trap entry reaches the kernel's handler in flash through `callx4`.
`iram` is the upper half of internal SRAM 0, on the instruction bus alone,
past the 16 KiB the instruction cache takes.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its
own on its link search path, defining `dram`, `drom`, `irom` and `iram`.

## Configuration

- **Toolchain.** The Xtensa target ships with Espressif's Rust toolchain,
  `esp`, 1.100 or newer (`espup install`). The board's `[env]` selects it
  (`RUSTUP_TOOLCHAIN`) and builds `core` for the target
  (`CARGO_UNSTABLE_BUILD_STD`); `rust-lld` links.
- **Board manifest.** `features = ["khal-esp32s3"]` with
  `default-features = false` and
  `kernel_features = ["multithreading", "async", "raii-locks"]`,
  `[linker] script = "scars-khal.x"` (`default.lds`, which `build.rs`
  installs under that name on the link search path, and which includes
  `scars.x`, `memory.x` and `defmt.x`) on
  `xtensa-esp32s3-none-elf`.
- **`[env]`.** `SCARS_TIMER_FREQ_HZ`, the SYSTIMER's tick rate, which the
  chip fixes, 16 MHz when unset; `SYSTIMER_TARGET0_SOURCE` and
  `SYSTIMER_TARGET1_SOURCE`, the matrix source numbers of comparators 0
  and 1's interrupts, 57 and 58 when unset.
- **Runner.** probe-rs with `--chip esp32s3`, over the chip's built-in
  USB-Serial-JTAG.
