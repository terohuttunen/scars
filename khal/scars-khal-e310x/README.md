# scars-khal-e310x

The SCARS kernel HAL (KHAL) for the SiFive E310, one RV32IMAC hart, built
on `scars-arch-riscv`. The `e310x-qemu` board runs it on QEMU's `sifive_e`
machine (`khal-e310x` in the `scars` crate).

## Kernel resources

| Resource | Use |
| --- | --- |
| CLINT `mtime` | The monotonic clock, 64-bit |
| CLINT `mtimecmp` | The kernel alarm, through the machine timer interrupt |
| `mie.MTIE` | Masks the kernel alarm while the threshold is set |
| PLIC | Interrupt enables, priorities, threshold, claim and complete for hart 0 |
| `mie.MEIE` | Machine external interrupts, set at `init` |
| `mstatus.MIE` | The local lock, and the masking `set_wakeup` holds outside its count |
| `mscratch` | The running thread's context; zero inside a trap and before the first thread |
| `mtvec` | `_trap_vector`, the trap entry of `scars-arch-riscv` |
| ISR stack | 4 KiB at the bottom of `.bss`, above a 32-byte guard, for traps from a thread and the traps that nest in them |
| PMP entries 0 to 2 | The stack guards: entry 0, locked, a NAPOT region without permissions over the ISR stack's lowest 32 bytes; entry 1 a NAPOT region without permissions over the 32 bytes at the low end of the running thread's stack, moved at each return to a thread; entry 2 every permission over the address space. Programmed when the core starts its first thread; the lock keeps entry 0 until the hart resets |
| `mstatus.MPRV` | Set when the core starts its first thread: an `mret` into a thread leaves `MPP` at user mode, which checks the thread's loads and stores against the PMP entries. A trap from a thread sets `MPP` to machine mode, which the unlocked entries do not check; a handler a nested trap returns to runs with `MPP` at user mode, on the ISR stack |
| Semihosting | Exit codes, and defmt output (`defmt-semihosting`); `println!` with the `semihosting` feature |

`portable-atomic` takes `unsafe-assume-single-core`: its 64-bit atomics
mask interrupts around each operation. A build that also turns on its
`critical-section` feature fails to compile.

The service call is not an interrupt: a request sets a flag, and the
service call runs as the outermost trap returns to a thread, or through
an `ecall` from a thread, whichever comes first while the thread admits
it. Harts other than hart 0 park in `wfi` at reset.

## Clock and alarm

`mtime` counts at `TIMER_FREQ_HZ`, the `SCARS_TIMER_FREQ_HZ` the build
sets (see Configuration). `clock_ticks` reads `mtimeh`, `mtime` and `mtimeh`
again, and repeats on a change of the high word. It wraps after 2^64
ticks.

`set_wakeup` writes `mtimecmph` to `u32::MAX`, `mtimecmp` to the
target's low word and `mtimecmph` to its high word, so no intermediate
value lies below the target. The machine timer interrupt stays asserted
while `mtime` is at or past `mtimecmp`, so a target already reached
traps at once. The alarm's trap disarms the timer and requests the
kernel alarm, which runs with the service call.

## Interrupts and priorities

SCARS priority `p` is PLIC priority `p + 1`, for `p` from 0 to
`MAX_INTERRUPT_PRIORITY`, 6. PLIC priority 0 never interrupts.

- SCARS priority 0 is the kernel's level: the service call and the
  alarm. A source at interrupt priority 0 shares it.
- `Some(t)` as the threshold writes PLIC threshold `t + 1`, which masks
  SCARS priority `t` and below, and clears `mie.MTIE`, which masks the
  alarm. `None` writes 0 and sets `mie.MTIE`. A thread that drops its
  threshold to `None` runs a requested service call.
- `claim_interrupt` raises the threshold to the claimed source's priority
  and sets `mstatus.MIE`: a source of higher priority preempts the
  handler. `complete_interrupt` clears `mstatus.MIE` and restores the
  threshold. A trap that interrupts a handler is saved on the ISR stack.
- `MAX_INTERRUPT_NUMBER` is 52. `KERNEL_INTERRUPTS` is empty: neither the
  alarm nor the service call is a PLIC source.
- A syscall runs with `mstatus.MIE` as its caller had it: interrupts
  above the caller's threshold preempt it.

The trap entry saves the PLIC threshold, at `_int_threshold_addr`, into
the interrupted thread's context, and the exit to a thread restores the
thread's own.

## Limitations

- **Interrupt masking and the clock.** `mtime` is 64-bit in hardware:
  masking interrupts for any length leaves `clock_ticks` correct. The
  kernel alarm runs once the masking ends.
- **Resolution.** At 32 768 Hz, the `e310x-qemu` rate, a tick is about
  30.5 µs, and a `Duration` rounds up to whole ticks.
- **Thread stacks.** `MIN_STACK_SIZE` is 0: `Context::init` writes the
  initial state into the context and nothing to the stack. Stacks are
  32-byte aligned, the alignment of the guard's NAPOT region. The lowest
  32 bytes of each `Stack` are its guard (`STACK_GUARD_SIZE` is
  `Some(32)`): a load or store to it raises a load or store access
  fault, `mcause` 5 or 7, with the address in `mtval`. A frame larger
  than the guard can write below it without an access to it.
- **FPU.** RV32IMAC has none.
- **Interrupt stack.** The ISR stack is 4 KiB, above its 32-byte guard
  in PMP entry 0: a load or store to the guard raises a load or store
  access fault, `mcause` 5 or 7, in machine mode. A nested trap whose
  80-byte frame does not fit above the guard saves none: a fault runs
  the kernel's fault path from the top of the ISR stack, the
  interrupted handlers' frames discarded, and an interrupt or
  environment call takes a store access fault at the guard's low end,
  `mtval` `_isr_stack_start`, which does the same. A frame larger than
  the guard can write below it without an access to it.
  `SCARS_ISR_STACK_SIZE` sets its size in bytes, rounded up to a
  multiple of 16.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of 1 KiB; `SCARS_IDLE_STACK_SIZE` sets its size in bytes.
- **RAM.** The board builds the kernel without `priority-inheritance`
  and `raii-locks`, which fits it in the 16 KiB of RAM.

## Memory

`memory.x`, copied to `OUT_DIR`: flash at `0x20400000` and RAM at
`0x80000000`, 16 KiB. `default.lds` lays out `.text` and `.rodata` in
flash, and `.data` and `.bss` in RAM, with the ISR stack and its guard
at the start of `.bss`, aligned to 32 bytes. It also provides
`_plic_base`, `0x0C000000`, and `_int_threshold_addr`, `0x0C200000`,
hart 0's machine-mode threshold register.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its
own on its link search path, defining `flash` and `ram`.

## Configuration

- **Board manifest.** `features = ["khal-e310x"]` with
  `default-features = false` and
  `kernel_features = ["multithreading", "async", "bench-large"]`,
  `[linker] script = "scars-khal.x"` (`default.lds`, which `build.rs`
  installs under that name on the link search path, and which includes
  `scars.x`, `memory.x` and `defmt.x`) on
  `riscv32imac-unknown-none-elf`.
- **`SCARS_TIMER_FREQ_HZ`.** The rate `mtime` counts at, which the chip
  fixes, read from the build environment (`[env]` in the board manifest
  or `.cargo/config.toml`), 10 MHz when unset.
  `e310x-qemu` sets 32 768, the rate QEMU's `sifive_e` machine and the
  chip's real-time clock run `mtime` at.
- **Runner.** `qemu-system-riscv32 -machine sifive_e -cpu sifive-e31`
  with semihosting on stdio; QEMU reports the semihosting exit code.
