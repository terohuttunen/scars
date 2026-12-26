# scars-khal-stm32f1

The SCARS kernel HAL (KHAL) for the STM32F103, one Cortex-M3 core without
an FPU, built on `scars-arch-cortex-m`. The `nucleo-f103rb` board runs it
on an STM32F103RB (`chip-stm32f103`, which turns on `khal-stm32f1` in the
`scars` crate).

## Kernel resources

| Resource | Use |
| --- | --- |
| TIM2 (16-bit) | Bits 0 to 15 of the monotonic clock; its CC1 compare is the kernel alarm |
| TIM3 (16-bit) | Bits 16 to 31 of the clock, counting TIM2's update events |
| TIM4 (16-bit) | Bits 32 to 47 of the clock, counting TIM3's update events |
| TIM2 interrupt line | The kernel alarm, at SCARS priority 0. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::InterruptReserved` |
| PendSV | The service call, at the lowest hardware priority (`0xFF`) |
| SVCall | Syscalls, at hardware priority 0, its reset value |
| BASEPRI | The interrupt threshold |
| PRIMASK | The local lock, and the masking `set_wakeup` holds outside its count |
| HardFault | Reported through the kernel's fault path and the fault hook, with the registers the core stacked and the fault status registers |
| MemManage, BusFault, UsageFault | Reported as HardFault is; enabled with the trap on division by zero (CCR's `DIV_0_TRP`) when the core starts its first thread. A fault before that, under PRIMASK, in a priority-0 handler or during another fault escalates to HardFault |
| SysTick, NMI, DebugMonitor | Defined by the arch crate as an endless loop; the kernel does not use SysTick |
| RCC, FLASH | Clock tree and flash wait states, set at `init` (see Configuration) |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |

The `critical-section` implementation (`scars_khal::critical_section_impl!`)
takes the local lock. defmt-rtt and the PAC's `Peripherals::take` run
under it with interrupts masked.

`portable-atomic` takes `unsafe-assume-single-core`: its 64-bit atomics,
the alarm target among them, mask interrupts around each operation. A
build that also turns on its `critical-section` feature fails to compile.

## Clock and alarm

TIM2 counts at `TIMER_FREQ_HZ`, 1 MHz unless the build sets it,
prescaled from the APB1 timer clock (64 MHz on the default clock tree). The update events of TIM2 and TIM3 are their trigger
outputs, which TIM3 takes on ITR1 and TIM4 on ITR2, each counting them
in external clock mode 1: the three form a 48-bit counter in hardware.
`clock_ticks` reads TIM4, TIM3, TIM2, then TIM3 and TIM4 again, and
repeats on a change of TIM3 or TIM4. The clock wraps to 0 after 2^48
ticks, about 8.9 years.

`set_wakeup` holds a target past the counter's last tick, `2^48 - 1`, at
that tick, stores it in `WAKEUP_TARGET` and writes its low 16 bits to
TIM2 CCR1. TIM2 matches them once in each 2^16-tick window, so the TIM2
interrupt runs every 65.536 ms while an alarm is set. A CC1 match runs
the kernel alarm once the 48-bit clock has reached the target, and
returns otherwise. A target the clock has reached by the end of
`set_wakeup`, its current tick included, gets its compare event from
software (`EGR.CC1G`).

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

- **Interrupt masking and the clock.** The counter counts in hardware:
  masking interrupts for any length leaves `clock_ticks` correct. The
  kernel alarm runs once the masking ends.
- **Thread stacks.** `MIN_STACK_SIZE` is 32 bytes, the exception frame
  `Context::init` writes below a new thread's stack pointer. Stacks are
  8-byte aligned.
- **Idle.** The idle thread's default hook is a `nop`, which keeps the
  core awake: while the core waits in `wfi`, probe-rs's RTT polling does
  not observe the kernel's output until the next halt.
- **Interrupt stack.** Handlers run on the main stack, from
  `_stack_start`, the top of RAM, down to `_stack_end`.
  `SCARS_ISR_STACK_SIZE` sets its size in bytes, rounded up to a
  multiple of 16, 2048 unset, and the link fails when it overlaps
  `.bss`, `.data` or `.uninit`. A heap at cortex-m-rt's `heap_start()`,
  the end of `.uninit`, takes the RAM below `_stack_end`. The khal does
  not check the stack for overflow.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of 1 KiB; `SCARS_IDLE_STACK_SIZE` sets its size in bytes.
- **Flash.** The image of the `scars` lib unit tests does not fit the
  128 KiB of flash; the board sets `lib_tests = false`, and the unit tests
  run on the `test` board.

## Memory

`memory-f103rb.x`, copied to `memory.x` in `OUT_DIR`: FLASH at
`0x08000000`, 128 KiB, and RAM at `0x20000000`, 20 KiB. There is no RAM
image layout.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its own
on its link search path, defining `FLASH` and `RAM`. A `memory.x` that
sets `_stack_end` places the main stack's low end, and the link fails
under `SCARS_ISR_STACK_SIZE`, which places it too. One that sets
`_stack_start` alone moves the main stack, its low end the stack's size
below `_stack_start`.

## Configuration

- **Board manifest.** `features = ["chip-stm32f103"]`,
  `[linker] script = "scars-khal.x"` (`default.lds`, which `build.rs`
  installs under that name on the link search path, and which includes
  `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m3"]` on `thumbv7m-none-eabi`.
- **Clock tree.** `init` first calls `_scars_configure_clocks`, which
  brings up the clock tree and returns its `ClockFrequencies`. The
  default, `configure_default_clocks`, runs SYSCLK at 64 MHz from the
  PLL on HSI/2 (×16), with AHB at 64 MHz, APB1 at 32 MHz (its timers at
  64 MHz) and APB2 at 64 MHz, 2 flash wait states and the prefetch buffer
  on. The HSE is not used, whatever the board's solder-bridge
  configuration. A board with another oscillator or speed replaces it
  with a function under `#[scars::configure_clocks]`, which owns RCC and
  FLASH, runs before the kernel starts and reports the frequencies it
  set.
- **Tick rate.** `SCARS_TIMER_FREQ_HZ` in the build environment (the
  board manifest's `[env]`, or the application's `.cargo/config.toml`)
  sets `TIMER_FREQ_HZ`; a value that is not a positive decimal number
  fails to compile. `init` raises `ClockError::TimerClock` when the APB1 timer clock
  is not a multiple of it, or the divider is past TIM2's 16-bit prescaler.
- **Debug probe.** The probe-rs runner passes `--no-catch-hardfault`, so
  the kernel reports a HardFault.
