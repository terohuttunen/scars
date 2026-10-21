# scars-khal-stm32f1

The SCARS kernel HAL (KHAL) for the STM32F103, one Cortex-M3 core without
an FPU, built on `scars-arch-cortex-m`. The `nucleo-f103rb` board runs it
on an STM32F103RB (`chip-stm32f103`, which turns on `khal-stm32f1` in the
`scars` crate).

## Kernel resources

| Resource | Use |
| --- | --- |
| TIM2 (16-bit) | Low 16 bits of the monotonic clock; its update interrupt extends the clock, its CC1 compare is the kernel alarm |
| TIM2 interrupt line | The clock extension and the kernel alarm, at SCARS priority 0. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::KernelInterrupt` |
| PendSV | The service call, at the lowest hardware priority (`0xFF`) |
| SVCall | Syscalls, at hardware priority 0, its reset value |
| BASEPRI | The interrupt threshold |
| PRIMASK | The local lock |
| HardFault | Reported through the kernel's fault path and the fault hook |
| MemManage, BusFault, UsageFault | Vectors that report the fault kind ICSR names; the khal leaves these handlers disabled, so their faults escalate to HardFault |
| SysTick, NMI, DebugMonitor | Defined by the arch crate as an endless loop; the kernel does not use SysTick |
| RCC, FLASH | Clock tree and flash wait states, set at `init` (see Configuration) |
| RTT | defmt output (`defmt-rtt`), the channel `printk!`/`printkln!` and the test framework write to |

The `critical-section` implementation (`scars_khal::critical_section_impl!`)
takes the local lock. defmt-rtt, `portable-atomic`'s 64-bit atomics (the
clock's high part and alarm target among them) and the PAC's
`Peripherals::take` run under it with interrupts masked.

## Clock and alarm

TIM2 counts at `TIMER_FREQ_HZ`, 1 MHz, prescaled from the 64 MHz APB1
timer clock, and wraps at `0xFFFF`. The bits above 15 are
`OVERFLOW_HIGH`, which the TIM2 interrupt increments on each update
event. `clock_ticks` reads `OVERFLOW_HIGH`, the update flag `UIF`, TIM2's
count and `UIF` again, and adds a wrap that `UIF` holds pending; it
repeats when `UIF` or `OVERFLOW_HIGH` changes across the read.

`set_wakeup` stores the 64-bit target in `WAKEUP_TARGET` and writes its
low 16 bits to CCR1 when the target lies in the current 2^16-tick window;
the update interrupt writes CCR1 once the window holding the target
begins. A CC1 match runs the kernel alarm once the 64-bit clock has
reached the target. A target the clock has reached by the end of
`set_wakeup` or of the update interrupt, its current tick included, gets
its compare event from software (`EGR.CC1G`).

## Interrupts and priorities

The NVIC has 4 priority bits, 16 hardware levels. SCARS priority `p` is
hardware priority `15 - p`, for `p` from 0 to `MAX_INTERRUPT_PRIORITY`, 14.
Hardware priority 0 is not a SCARS priority: BASEPRI cannot mask it.

- SCARS priority 0 is the kernel's level: TIM2 and PendSV. A handler at
  interrupt priority 0 shares it.
- `Some(t)` as the threshold writes BASEPRI for hardware priority
  `15 - t`, which masks SCARS priority `t` and below, the service call and
  TIM2 included. `None` writes 0, which masks nothing.
- `MAX_INTERRUPT_NUMBER` is 64, which covers the STM32F103's IRQ numbers.

SVCall keeps hardware priority 0, which no BASEPRI value masks: a thread
inside an interrupt-ceiling section takes its syscalls. No interrupt
line preempts a syscall's kernel work.

## Limitations

- **Interrupt masking and the clock.** `UIF` holds one wrap, so the TIM2
  interrupt runs within 2^16 ticks, 65.536 ms, of each wrap for the clock
  to stay correct. TIM2 is at the lowest priority: every interrupt
  handler holds it off, as do the service call with the event handlers
  and executors it runs, a thread's interrupt-ceiling sections and
  interrupt locks, and every holder of the local lock. A hold-off that
  spans more than one wrap counts one of them: the clock falls behind by
  65.536 ms for each of the others, for good, and a read inside the
  hold-off may return less than an earlier read. The kernel alarm runs
  once the hold-off ends.
- **Thread stacks.** `MIN_STACK_SIZE` is 32 bytes, the exception frame
  `Context::init` writes below a new thread's stack pointer. Stacks are
  8-byte aligned.
- **Idle.** The idle thread's default hook is a `nop`, which keeps the
  core awake: while the core waits in `wfi`, probe-rs's RTT polling does
  not observe the kernel's output until the next halt.
- **Interrupt stack.** Handlers run on the main stack, from the top of
  RAM down, which the khal does not bound.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of 1 KiB.
- **Flash.** The image of the `scars` lib unit tests does not fit the
  128 KiB of flash; the board sets `lib_tests = false`, and the unit tests
  run on the `test` board.

## Memory

`memory-f103rb.x`, copied to `memory.x` in `OUT_DIR`: FLASH at
`0x08000000`, 128 KiB, and RAM at `0x20000000`, 20 KiB. There is no RAM
image layout.

## Configuration

- **Board manifest.** `features = ["chip-stm32f103"]`,
  `[linker] script = "khal/scars-khal-stm32f1/default.lds"` (which
  includes `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m3"]` on `thumbv7m-none-eabi`.
- **Clock tree.** `init` runs SYSCLK at 64 MHz from the PLL on HSI/2
  (×16), with AHB at 64 MHz, APB1 at 32 MHz (its timers at 64 MHz) and
  APB2 at 64 MHz, 2 flash wait states and the prefetch buffer on. The HSE
  is not used, whatever the board's solder-bridge configuration.
- **Debug probe.** The probe-rs runner passes `--no-catch-hardfault`, so
  the kernel reports a HardFault.
