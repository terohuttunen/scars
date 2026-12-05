# scars-khal-sim

The SCARS kernel HAL (KHAL) for the pthreads-based simulator, which runs
the kernel as a Linux x86-64 process. The `sim` board runs it
(`khal-sim` in the `scars` crate). One simulated core.

## Simulated hardware

| Resource | Model |
| --- | --- |
| Threads | One pthread per kernel thread, on the thread's own `Stack`. The thread the kernel runs executes; every other one waits on a condition variable of its context |
| Syscalls and the service call | `SIGUSR1`, queued to the running thread with the trap as its payload |
| Interrupts | 32 virtual lines, `IRQ0` to `IRQ31` in `pac::Interrupt`, raised by `pend_interrupt(n)` and delivered as `SIGUSR2` |
| Clock | `CLOCK_MONOTONIC` |
| Alarm | A timer pthread, waiting on a condition variable with the target as its deadline, which queues `SIGALRM` to the running thread |
| Local lock | Blocks `SIGALRM` and `SIGUSR2` on the calling thread; `SIGUSR1` stays deliverable |
| Signal stacks | 256 KiB per thread unless `SCARS_ISR_STACK_SIZE` sets the size, allocated at its `Context::init`, on which its signal handlers run |
| Output | defmt, decoded in the process from its own ELF and written to stdout |

`KERNEL_INTERRUPTS` is empty: neither the alarm nor the service call is
a virtual line. The process's main thread starts the first kernel thread
and waits in `sigwait` for the rest of the run, with the three signals
blocked.

## Clock and alarm

The clock is `CLOCK_MONOTONIC` in ticks of `TIMER_FREQ_HZ`, 10 MHz, one
tick per 100 ns. `set_wakeup` hands the timer pthread its target, which
it waits for; a target already reached raises the alarm at once. The
`SIGALRM` handler runs the kernel alarm, or defers it while the
interrupted thread's threshold is set (see Interrupts and priorities).

## Interrupts and priorities

SCARS priorities run from 0 to `MAX_INTERRUPT_PRIORITY`, 7. The
controller holds the threshold as 0 for `None` and `t + 1` for
`Some(t)`, which masks SCARS priority `t` and below.

- SCARS priority 0 is the kernel's level: the alarm and the service
  call. A line at interrupt priority 0 shares it.
- `pend_interrupt(n)` marks line `n` pending and, when it is enabled
  and above the threshold, signals the running thread. The `SIGUSR2`
  handler dispatches every runnable line, highest priority first.
- `claim_interrupt` raises the threshold to the line's priority and
  unblocks `SIGUSR2`: a line of higher priority preempts the handler.
  `complete_interrupt` blocks it again and restores the threshold.
  `SIGUSR1` stays blocked while a handler runs: a service call a handler
  pends runs once the handler returns.
- A service call that finds the interrupted thread's interrupts disabled
  or its threshold set is deferred, and runs when the local lock's last
  release or the threshold's drop to `None` unmasks it. An alarm that
  finds the threshold set is deferred, and runs when the threshold drops
  to `None`.
- `MAX_INTERRUPT_NUMBER` is 31.

## Limitations

- **Timing.** Every thread is a host pthread under the host's scheduler:
  delays and response times are not bounded as on hardware, and a
  loaded host stretches them.
- **Interrupt masking and the clock.** The clock is the host's:
  masking interrupts for any length leaves `clock_ticks` correct.
- **Thread stacks.** `MIN_STACK_SIZE` is 0: `Context::init` writes
  nothing to the stack. A stack below the host's thread stack minimum
  (`PTHREAD_STACK_MIN`) faults at `Context::init`. Stacks are 16-byte
  aligned. The test stack tiers are 16 KiB each.
- **Signal stacks.** `SCARS_ISR_STACK_SIZE` sets the size of each
  thread's signal stack in bytes, rounded up to a multiple of 16. A size
  below the host's `MINSIGSTKSZ` compiles, and the thread faults with
  `ThreadStackInitFailed` at its first resume.
- **Idle.** The idle thread's default hook calls `sched_yield`.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of the host's `PTHREAD_STACK_MIN` bytes, 16 KiB on x86-64
  Linux; `SCARS_IDLE_STACK_SIZE` sets its size in bytes. A size below
  `PTHREAD_STACK_MIN` compiles, and the idle thread's `Context::init`
  faults with `ThreadStackInitFailed` at startup.
- **Exit.** `on_exit` ends the process with `exit`, `on_abort` with
  `abort`; a fault prints its report and exits with its code's
  `FaultCode::exit_code`, whose low byte, the fault's domain, is the
  process's exit status.

## Configuration

- **Board manifest.** `features = ["khal-sim"]` and
  `kernel_features = ["bench-large", "execution-time-monitor"]` on
  `x86_64-unknown-linux-gnu`, with `test_runner = "native"`.
- **Linking.** The binary links non-PIE and statically relocated
  (`-Crelocation-model=static`, `-no-pie`), with `[linker] script =
  "scars-khal.x"`, `sim-defmt.lds` as `build.rs` installs it on the link
  search path: defmt's format-string tag is the
  low 16 bits of a static's address, which the decoder matches against
  the link-time address. The script adds defmt's `.defmt` section to the
  host linker's default script, and `scars.x` provides the default trace
  hooks.
