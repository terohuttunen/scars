# scars-khal-stm32f0

The SCARS kernel HAL (KHAL) for the STM32F051, one Cortex-M0 core
(ARMv6-M), built on `scars-arch-cortex-m0`. The `stm32f0discovery` board
runs it on an STM32F051R8 (`chip-stm32f051`, which turns on `khal-stm32f0`
in the `scars` crate).

## Kernel resources

| Resource | Use |
| --- | --- |
| TIM2 (32-bit) | Low word of the monotonic clock; its CC1 compare is the kernel alarm |
| TIM3 (16-bit) | Bits 32 to 47 of the clock, counting TIM2's update events |
| TIM2 interrupt line | The kernel alarm, at SCARS priority 0. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::InterruptReserved` |
| PendSV | The service call, at the lowest hardware priority |
| SVCall | Syscalls, at the lowest hardware priority |
| PRIMASK | The interrupt threshold, the local lock, and the masking `set_wakeup` holds outside the lock's count |
| HardFault | Reported through the kernel's fault path and the fault hook, with the registers the core stacked |
| SysTick, NMI | Defined by the arch crate as an endless loop; the kernel does not use SysTick |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |

The `critical-section` implementation (`scars_khal::critical_section_impl!`)
takes the local lock. defmt-rtt, `portable-atomic`'s atomics (the alarm
target among them) and the PAC's `Peripherals::take`
run under it with interrupts masked.

## Clock and alarm

TIM2 counts at `TIMER_FREQ_HZ`, 1 MHz unless the build sets it,
prescaled from the APB timer clock (8 MHz on the default clock tree). TIM2's update event is its trigger output, which TIM3 takes
on ITR1 and counts in external clock mode 1: the two form a 48-bit
counter in hardware. `clock_ticks` reads TIM3, TIM2 and TIM3 again, and
repeats on a TIM3 change. The clock wraps to 0 after 2^48 ticks, about
8.9 years.

`set_wakeup` holds a target past the counter's last tick, `2^48 - 1`, at
that tick, stores it in `WAKEUP_TARGET` and writes its low word to TIM2
CCR1. A CC1 match runs the kernel alarm once the 48-bit clock has
reached the target. A target the clock has reached by the end of
`set_wakeup`, its current tick included, gets its compare event from
software (`EGR.CC1G`).

## Interrupts and priorities

The NVIC has 2 priority bits, 4 hardware levels. SCARS priority `p` is
hardware priority `3 - p`, for `p` from 0 to `MAX_INTERRUPT_PRIORITY`, 3.

- SCARS priority 0 is the kernel's level: TIM2, PendSV and SVCall.
  A handler at interrupt priority 0 shares it.
- ARMv6-M has no BASEPRI, and the threshold is binary: `Some(_)`, at any
  ceiling, masks every interrupt through PRIMASK, and `None` unmasks them
  unless the local lock holds them. `get_interrupt_threshold` returns the
  threshold last set. A section of an interrupt ceiling holds off every
  interrupt handler, whatever the ceiling.
- `MAX_INTERRUPT_NUMBER` is 32, which covers the STM32F051's IRQ numbers.

The threshold and the local lock share PRIMASK, and each unmasks only
when the other holds no mask, in whatever order the two are released.
A thread switch saves and restores PRIMASK in the thread's context.

## Limitations

- **Interrupt masking and the clock.** The counter counts in hardware:
  masking interrupts for any length leaves `clock_ticks` correct. The
  kernel alarm runs once the masking ends.
- **Faults.** ARMv6-M takes every fault as HardFault; the kernel reports
  it as one.
- **Thread stacks.** `MIN_STACK_SIZE` is 32 bytes, the exception frame
  `Context::init` writes below a new thread's stack pointer. Stacks are
  8-byte aligned.
- **Idle.** The idle thread's default hook is a `nop`, which keeps the
  core awake.
- **Interrupt stack.** Handlers run on the main stack, from
  `_stack_start`, the top of RAM, down to `_stack_end`.
  `SCARS_ISR_STACK_SIZE` sets its size in bytes, rounded up to a
  multiple of 16, 1024 unset, and the link fails when it overlaps
  `.bss`, `.data` or `.uninit`. A heap at cortex-m-rt's `heap_start()`,
  the end of `.uninit`, takes the RAM below `_stack_end`. The khal does
  not check the stack for overflow.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of 1 KiB; `SCARS_IDLE_STACK_SIZE` sets its size in bytes.
- **RAM and flash.** The board builds the kernel without
  `priority-inheritance` and `raii-locks`, sizes the test stack tiers at
  512, 768 and 1024 bytes through `SCARS_TEST_STACK_SMALL`, `_MEDIUM`
  and `_LARGE`, sizes the main stack at 768 bytes through
  `SCARS_ISR_STACK_SIZE`, and sets `lib_tests = false`: the image of the
  `scars` lib unit tests does not fit the 64 KiB of flash, and they run
  on the `test` board.

## Memory

`memory-f051r8.x`, copied to `memory.x` in `OUT_DIR`: FLASH at
`0x08000000`, 64 KiB, and RAM at `0x20000000`, 8 KiB. There is no RAM
image layout.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its own
on its link search path, defining `FLASH` and `RAM`. A `memory.x` that
sets `_stack_end` places the main stack's low end, and the link fails
under `SCARS_ISR_STACK_SIZE`, which places it too. One that sets
`_stack_start` alone moves the main stack, its low end the stack's size
below `_stack_start`.

## Configuration

- **Board manifest.** `features = ["chip-stm32f051"]` with
  `default-features = false` and
  `kernel_features = ["multithreading", "async"]`,
  `[linker] script = "scars-khal.x"` (`default.lds`, which `build.rs`
  installs under that name on the link search path, and which includes
  `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m0"]` on `thumbv6m-none-eabi`.
- **Clock tree.** `init` first calls `_scars_configure_clocks`, which
  brings up the clock tree and returns its `ClockFrequencies`. The
  default, `configure_default_clocks`, leaves the chip on its reset
  clock, the 8 MHz HSI without the PLL: SYSCLK, AHB and APB at 8 MHz. A
  board with another oscillator or speed replaces it with a function
  under `#[scars::configure_clocks]`, which owns RCC and FLASH, runs
  before the kernel starts and reports the frequencies it set.
- **Tick rate.** `SCARS_TIMER_FREQ_HZ` in the build environment (the
  board manifest's `[env]`, or the application's `.cargo/config.toml`)
  sets `TIMER_FREQ_HZ`; a value that is not a positive decimal number
  fails to compile. `init` raises `ClockError::TimerClock` when the APB timer clock
  is not a multiple of it, or the divider is past TIM2's 16-bit prescaler.
- **Debug probe.** The probe-rs runner passes `--no-catch-hardfault`, so
  the kernel reports a HardFault.
