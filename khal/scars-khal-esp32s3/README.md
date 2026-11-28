# scars-khal-esp32s3

The SCARS kernel HAL (KHAL) for the ESP32-S3's PRO CPU, core 0, an
Xtensa LX7, built on `scars-arch-xtensa`. The `esp32s3` board runs it
(`khal-esp32s3` in the `scars` crate). The APP CPU, core 1, stays held
in reset as the bootloader leaves it.

## Kernel resources

| Resource | Use |
| --- | --- |
| SYSTIMER counter unit 0 | The monotonic clock, 52-bit |
| SYSTIMER comparator 0 | The kernel alarm, in target (one-shot) mode on unit 0 |
| CPU line 0 (`KERNEL_LINE`) | Level 1, fed by `SYSTIMER_TARGET0_INT` through the interrupt matrix. The source is listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::InterruptReserved` |
| CPU lines 1, 19 and 23 (`PRIORITY_LINES`) | Levels 1, 2 and 3: the lines of interrupt priorities 0, 1 and 2 |
| CPU line 7 | The level-1 software interrupt, which delivers a thread's request of the service call |
| CPU line 16 | Internal; the matrix routes a disabled source there, which disconnects it |
| Interrupt matrix | Routes peripheral sources to CPU lines |
| `PS.INTLEVEL` | The interrupt threshold, the local lock, and the masking `set_wakeup` holds outside its count |
| `THREADPTR` | The running thread's frame; zero inside a trap and before the first thread |
| `VECBASE` | `_scars_vector_table` in `scars-arch-xtensa`, at the start of `.text` |
| `CPENABLE` | The FPU, enabled at entry; every trap frame saves its registers |
| ISR stack | 8 KiB at the bottom of `.bss`, for traps from a thread, the traps that nest in them, and startup |
| Watchdogs | Turned off by the first instructions of `_start`: the RTC watchdog and both timer-group watchdogs disabled, the super watchdog fed by hardware |
| Caches | Configured by `_start` through the ROM: a 16 KiB instruction cache in the lower half of internal SRAM 0, a 32 KiB data cache at the top of internal SRAM 2, 8 ways and 32-byte lines each |
| App descriptor | `esp_app_desc`, the descriptor the second-stage bootloader checks |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |
| Semihosting | Exit codes, while a debugger is attached |

The service call is work, not an interrupt of its own: it runs as the
outermost trap returns to a thread at INTLEVEL 0. A thread that requests
it pends the software interrupt, which traps once the thread's INTLEVEL
drops to 0. The CCOMPARE timers of the core are not used.

## Clock and alarm

SYSTIMER unit 0 counts at `TIMER_FREQ_HZ`, the `SYSTIMER_FREQ_HZ` the
build sets, 16 MHz: the crystal's 40 MHz divided by 2.5. It counts on
while core 1 is held. `clock_ticks` latches the counter, waits for the
latch, reads the two halves and the low half again, and repeats on a
change of the low half. The counter is 52-bit and wraps after 2^52
ticks, about 8.9 years.

`set_wakeup` holds a target past the counter's last tick, `2^52 - 1`, at
that tick. It stops comparator 0, clears its raised alarm, loads the
target and starts it again. The alarm is level-triggered; its trap
clears it at the SYSTIMER and requests the kernel alarm, which runs with
the service call.

## Interrupts and priorities

A SCARS interrupt number is a peripheral interrupt source, 0 to 98. The
CPU lines' levels are fixed in the core, so each interrupt priority has
a line of its own, and the matrix routes an enabled source to its
priority's line. `init` disconnects every source and enables the kernel's
lines alone, which drops the boot ROM's mappings.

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
- **Cores.** Core 0 alone runs the kernel; `NUM_CORES` is 1.
- **Thread stacks.** `MIN_STACK_SIZE` is 0: `Context::init` writes the
  initial state into the context and nothing to the stack. A trap spills
  the thread's register windows to its stack, which windowed frames grow
  by up to 48 bytes each. Stacks are 16-byte aligned.
- **Interrupt stack.** The ISR stack is 8 KiB (`ISR_STACK_SIZE` in
  `default.lds`), with no overflow check.
- **Code size.** `.text` and its literals share one flash-mapped
  segment, and every `l32r` reaches back at most 256 KiB to its literal.

## Memory

| Region | Origin | Length | Holds |
| --- | --- | --- | --- |
| `drom` | `0x3C000020` | `0x3FFFE0` | `.rodata`, read through the data cache |
| `irom` | `0x42000000` | `0x400000` | the vector table, literals and `.text`, executed in place through the instruction cache |
| `iram` | `0x40374000` | `0x4000` | `.iram_text`: `_start`, from `start.S`, and its literals |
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
`iram` is the upper half of internal SRAM 0, on the instruction bus alone,
past the 16 KiB the instruction cache takes.

## Configuration

- **Toolchain.** The Xtensa target ships with Espressif's Rust toolchain,
  `esp`, 1.100 or newer (`espup install`). The board's `[env]` selects it
  (`RUSTUP_TOOLCHAIN`) and builds `core` for the target
  (`CARGO_UNSTABLE_BUILD_STD`); `rust-lld` links.
- **Board manifest.** `features = ["khal-esp32s3"]` with
  `default-features = false` and
  `kernel_features = ["multithreading", "async", "raii-locks"]`,
  `[linker] script = "khal/scars-khal-esp32s3/default.lds"` (which
  includes `scars.x`, `memory.x` and `defmt.x`) on
  `xtensa-esp32s3-none-elf`.
- **`[env]`.** `SYSTIMER_FREQ_HZ`, the SYSTIMER's tick rate, 16 MHz when
  unset; `SYSTIMER_TARGET0_SOURCE`, the matrix source number of
  comparator 0's interrupt, 57 when unset.
- **Runner.** probe-rs with `--chip esp32s3`, over the chip's built-in
  USB-Serial-JTAG.
