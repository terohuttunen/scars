# scars-khal-esp32c6

The SCARS kernel HAL (KHAL) for the ESP32-C6's high-performance core, one
RV32IMAC hart, built on `scars-arch-riscv`. The `esp32c6` board runs it
(`khal-esp32c6` in the `scars` crate). The low-power core is not used.

## Kernel resources

| Resource | Use |
| --- | --- |
| SYSTIMER counter unit 0 | The monotonic clock, 52-bit |
| SYSTIMER comparator 0 | The kernel alarm, in target (one-shot) mode on unit 0 |
| CPU interrupt line 1 (`ALARM_CPU_INT`) | The alarm's line, at SCARS priority 0, fed by `SYSTIMER_TARGET0_INTR` through the interrupt matrix. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::InterruptReserved` |
| CPU interrupt controller (`PLIC_MX`) | Line enables, priorities and the threshold |
| Interrupt matrix | Routes peripheral sources to CPU lines |
| `mstatus.MIE` | The local lock, and the masking `set_wakeup` holds outside its count |
| `mscratch` | The running thread's context; zero inside a trap and before the first thread |
| `mtvec` | `_trap_vector_table` in `start.S`: 32 entries, each a jump to `scars-arch-riscv`'s `_trap_vector`, at the 256-byte-aligned base the core's vectored mode takes |
| ISR stack | 4 KiB at the bottom of `.bss`, for traps from a thread and the traps that nest in them |
| Watchdogs | Turned off at entry: the LP watchdog and both timer-group watchdogs disabled, the super watchdog fed by hardware |
| App descriptor | `esp_app_desc`, the descriptor the second-stage bootloader checks |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |
| Semihosting | Exit codes, while a debugger is attached |

`portable-atomic` takes `unsafe-assume-single-core`: its 64-bit atomics
mask interrupts around each operation. A build that also turns on its
`critical-section` feature fails to compile.

The service call is not an interrupt: a request sets a flag, and the
service call runs as the outermost trap returns to a thread, or through
an `ecall` from a thread, whichever comes first while the thread admits
it. The CLINT timer is not used.

## Clock and alarm

SYSTIMER unit 0 counts at `TIMER_FREQ_HZ`, the `SCARS_TIMER_FREQ_HZ` the
build sets, 16 MHz: the crystal's 40 MHz divided by 2.5. `clock_ticks`
latches the counter, waits for the latch, reads the two halves and the
low half again, and repeats on a change of the low half. The counter is
52-bit and wraps after 2^52 ticks, about 8.9 years.

`set_wakeup` holds a target past the counter's last tick, `2^52 - 1`, at
that tick. It stops comparator 0, clears its raised alarm, loads the
target and starts it again: a target the counter has reached raises the
alarm at once. The alarm is level-triggered; its trap clears it at the
SYSTIMER and requests the kernel alarm, which runs with the service
call.

## Interrupts and priorities

The controller arbitrates 32 CPU lines, and a SCARS interrupt number is
a line: a peripheral reaches one through `Esp32C6::map_source(source,
line)`. Lines 0, 3, 4 and 7 are the core-local interrupts, which the
threshold does not mask and the matrix does not route to; enabling,
disabling, prioritizing or mapping one panics. Line 1 is the alarm's, so an
application has lines 2, 5, 6 and 8 to 31. `init` disconnects every
source in the matrix and disables every line, which drops the boot ROM's
mappings.

SCARS priority `p` is controller priority `p`, for `p` from 0 to
`MAX_INTERRUPT_PRIORITY`, 14.

- SCARS priority 0 is the kernel's level: the alarm and the service
  call. A line at interrupt priority 0 shares it.
- `Some(t)` as the threshold writes controller threshold `t + 1`, which
  masks SCARS priority `t` and below, the alarm and the service call
  included. `None` writes 0. A thread that drops its threshold to
  `None` runs a requested service call.
- `claim_interrupt` reads the line from `mcause`, raises the threshold to
  the line's priority and sets `mstatus.MIE`: a line of higher priority
  preempts the handler. `complete_interrupt` clears `mstatus.MIE` and
  restores the threshold. A trap that interrupts a handler is saved on
  the ISR stack.
- Every change to the controller's registers is completed with a `fence`
  ahead of the next setting of `mstatus.MIE`.
- A syscall runs with `mstatus.MIE` as its caller had it: interrupts
  above the caller's threshold preempt it.

The trap entry saves the controller threshold, at `_int_threshold_addr`,
into the interrupted thread's context, and the exit to a thread restores
the thread's own.

## Limitations

- **Interrupt masking and the clock.** The counter counts in hardware:
  masking interrupts for any length leaves `clock_ticks` correct. The
  kernel alarm runs once the masking ends.
- **Clock range.** After 2^52 ticks, about 8.9 years of uptime,
  `Instant::now()` returns to 0.
- **System clock.** `init` leaves the CPU clock as the bootloader set
  it.
- **Exit.** With no debugger attached, an exit, abort or fault parks the
  core with interrupts disabled, where the next debugger connection finds
  it.
- **Thread stacks.** `MIN_STACK_SIZE` is 0: `Context::init` writes the
  initial state into the context and nothing to the stack. Stacks are
  16-byte aligned.
- **FPU.** RV32IMAC has none.
- **Interrupt stack.** The ISR stack is 4 KiB, with no overflow check.
  `SCARS_ISR_STACK_SIZE` sets its size in bytes, rounded up to a
  multiple of 16.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of 1 KiB; `SCARS_IDLE_STACK_SIZE` sets its size in bytes.

## Memory

| Region | Origin | Length | Holds |
| --- | --- | --- | --- |
| `rom` | `0x42000020` | `0x3FFFE0` | `.rodata` and `.text`, executed in place from flash |
| `ram` | `0x40800000` | `0x6E610` | `.data`, `.bss` with the ISR stack, and the RTT buffer |

The second-stage bootloader takes an image of exactly two flash-mapped
segments: `.rodata`, with the app descriptor at its start, at image
offset `0x20`, and `.text` on its own 64 KiB MMU page. It copies `.data`
into SRAM; the startup code zeroes `.bss`. An image of one mapped segment
is never started. `default.lds` also provides `_int_threshold_addr`,
`0x20001090`, the controller's threshold register.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its
own on its link search path, defining `ram` and `rom`.

## Configuration

- **Board manifest.** `features = ["khal-esp32c6"]` with
  `default-features = false` and
  `kernel_features = ["multithreading", "async", "raii-locks"]`,
  `[linker] script = "scars-khal.x"` (`default.lds`, which `build.rs`
  installs under that name on the link search path, and which includes
  `scars.x`, `memory.x` and `defmt.x`) on
  `riscv32imac-unknown-none-elf`.
- **`[env]`.** `SCARS_TIMER_FREQ_HZ`, the SYSTIMER's tick rate, which the
  chip fixes, 16 MHz when unset; `SYSTIMER_TARGET0_SOURCE`, the matrix
  source number of comparator 0's interrupt, 57 when unset.
- **Runner.** probe-rs with `--chip esp32c6`, over the chip's built-in
  USB-Serial-JTAG.
