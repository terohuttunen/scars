# scars-khal-stm32f0

The SCARS kernel HAL (KHAL) for the STM32F051, one Cortex-M0 core
(ARMv6-M), built on `scars-arch-cortex-m0`. The `stm32f0discovery` board
runs it on an STM32F051R8 (`chip-stm32f051`, which turns on `khal-stm32f0`
in the `scars` crate).

## Kernel resources

| Resource | Use |
| --- | --- |
| TIM2 | Low 16 bits of the monotonic clock, wrapping at `0xFFFF`; its update interrupt extends the clock, its CC1 compare is the kernel alarm |
| TIM2 interrupt line | The clock extension and the kernel alarm, at SCARS priority 0. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::KernelInterrupt` |
| PendSV | The service call, at the lowest hardware priority |
| SVCall | Syscalls, at the lowest hardware priority |
| PRIMASK | The interrupt threshold and the local lock |
| HardFault | Reported through the kernel's fault path and the fault hook |
| SysTick, NMI | Defined by the arch crate as an endless loop; the kernel does not use SysTick |
| RTT | defmt output (`defmt-rtt`), the channel `printk!`/`printkln!` and the test framework write to |

The `critical-section` implementation (`scars_khal::critical_section_impl!`)
takes the local lock. defmt-rtt, `portable-atomic`'s atomics (the clock's
high part and alarm target among them) and the PAC's `Peripherals::take`
run under it with interrupts masked.

## Clock and alarm

TIM2 counts at `TIMER_FREQ_HZ`, 1 MHz, prescaled from the 8 MHz APB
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

The NVIC has 2 priority bits, 4 hardware levels. SCARS priority `p` is
hardware priority `3 - p`, for `p` from 0 to `MAX_INTERRUPT_PRIORITY`, 3.

- SCARS priority 0 is the kernel's level: TIM2, PendSV and SVCall.
  A handler at interrupt priority 0 shares it.
- ARMv6-M has no BASEPRI, and the threshold is binary: `Some(_)`, at any
  ceiling, masks every interrupt through PRIMASK, and `None` unmasks them
  unless the local lock holds them. `get_interrupt_threshold` reads back
  `Some(0)` while the threshold is set. A section of an interrupt ceiling
  holds off every interrupt handler, whatever the ceiling.
- `MAX_INTERRUPT_NUMBER` is 32, which covers the STM32F051's IRQ numbers.

The threshold and the local lock share PRIMASK, and each unmasks only
when the other holds no mask, in whatever order the two are released.
A thread switch saves and restores PRIMASK in the thread's context.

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
- **Faults.** ARMv6-M takes every fault as HardFault; the kernel reports
  it as one.
- **Thread stacks.** `MIN_STACK_SIZE` is 32 bytes, the exception frame
  `Context::init` writes below a new thread's stack pointer. Stacks are
  8-byte aligned.
- **Idle.** The idle thread's default hook is a `nop`, which keeps the
  core awake.
- **Interrupt stack.** Handlers run on the main stack, from the top of
  RAM down, which the khal does not bound.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of 1 KiB.
- **RAM and flash.** The board builds the kernel without
  `priority-inheritance` and `raii-locks`, sizes the test stack tiers at
  512, 768 and 1024 bytes through `SCARS_TEST_STACK_SMALL`, `_MEDIUM` and
  `_LARGE`, and sets `lib_tests = false`: the image of the `scars` lib
  unit tests does not fit the 64 KiB of flash, and they run on the `test`
  board.

## Memory

`memory-f051r8.x`, copied to `memory.x` in `OUT_DIR`: FLASH at
`0x08000000`, 64 KiB, and RAM at `0x20000000`, 8 KiB. There is no RAM
image layout.

## Configuration

- **Board manifest.** `features = ["chip-stm32f051"]` with
  `default-features = false` and
  `kernel_features = ["multithreading", "async"]`,
  `[linker] script = "khal/scars-khal-stm32f0/default.lds"` (which
  includes `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m0"]` on `thumbv6m-none-eabi`.
- **Clock tree.** `init` leaves the chip on its reset clock, the 8 MHz
  HSI without the PLL: SYSCLK, AHB and APB at 8 MHz.
- **Debug probe.** The probe-rs runner passes `--no-catch-hardfault`, so
  the kernel reports a HardFault.
