# scars-khal-stm32f4

The SCARS kernel HAL (KHAL) for the STM32F4 family, one Cortex-M4F core,
built on `scars-arch-cortex-m`. The `stm32f429i-disco` board runs it on an
STM32F429ZI (`chip-stm32f429`), the `nucleo-f446ze` board on an STM32F446ZE
(`chip-stm32f446`). Each `chip-*` feature of the `scars` crate turns on
`khal-stm32f4` and selects the chip's PAC and memory layout.

## Kernel resources

| Resource | Use |
| --- | --- |
| TIM2 (32-bit) | Low word of the monotonic clock; its CC1 compare is the kernel alarm |
| TIM5 (32-bit) | High word of the clock, counting TIM2's update events; its CCR1 holds the alarm's high word |
| TIM2 interrupt line | The kernel alarm, at SCARS priority 0. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::InterruptReserved` |
| PendSV | The service call, at the lowest hardware priority (`0xFF`) |
| SVCall | Syscalls, at hardware priority 0, its reset value |
| BASEPRI | The interrupt threshold |
| PRIMASK | The local lock, and the masking `set_wakeup` holds outside its count |
| HardFault | Reported through the kernel's fault path and the fault hook, with the registers the core stacked and the fault status registers |
| MemManage, BusFault, UsageFault | Reported as HardFault is; enabled with the trap on division by zero (CCR's `DIV_0_TRP`) when the core starts its first thread. A fault before that, under PRIMASK, in a priority-0 handler or during another fault escalates to HardFault |
| SysTick, NMI, DebugMonitor | Defined by the arch crate as an endless loop; the kernel does not use SysTick |
| MPU | The stack guards in the two highest regions, without access, privileged or not, or execution: the highest over the 128 bytes at the low end of the running thread's stack, 32 built without the FPU, which the context switch moves; the next over the main stack's lowest 256 bytes, from `_stack_end` up. The core enables the MPU with `PRIVDEFENA` when it starts its first thread |
| RCC, PWR, FLASH | Clock tree, voltage scaling, flash wait states and the ART accelerator, set at `init` (see Configuration) |
| DMA1 clock | Enabled at `init` and, through `RCC_AHB1LPENR`'s reset value, kept on in Sleep: an AHB master clocked while the idle thread sleeps in `wfi`, under which the debug port's reads through the bus matrix return memory (ES0206 2.2.3 workaround). The khal does not use the controller |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |

The `critical-section` implementation (`scars_khal::critical_section_impl!`)
takes the local lock. defmt-rtt and the PAC's `Peripherals::take` run
under it with interrupts masked.

`portable-atomic` takes `unsafe-assume-single-core`: its 64-bit atomics
mask interrupts around each operation. A build that also turns on its
`critical-section` feature fails to compile.

## Clock and alarm

TIM2 counts at `TIMER_FREQ_HZ`, 10 MHz unless the build sets it,
prescaled from the APB1 timer clock (90 MHz on the default clock tree). TIM2's update event is its trigger output, which TIM5 counts
in external clock mode 1, so the two form a 64-bit counter in hardware.
`clock_ticks` reads TIM5, TIM2 and TIM5 again, and repeats on a TIM5
change. The clock wraps after 2^64 ticks.

`set_wakeup` writes the target's low word to TIM2 CCR1 and its high word
to TIM5 CCR1. A TIM2 match raises the TIM2 interrupt, whose handler
compares TIM5's count with TIM5 CCR1, unsigned, and returns while the
count is below it; otherwise it runs the kernel alarm. A target the clock
has reached by the end of `set_wakeup`, its current tick included, gets
its compare event from software (`EGR.CC1G`).

## Interrupts and priorities

The NVIC has 4 priority bits, 16 hardware levels. SCARS priority `p` is
hardware priority `15 - p`, for `p` from 0 to `MAX_INTERRUPT_PRIORITY`, 14.
Hardware priority 0 is not a SCARS priority: BASEPRI cannot mask it.

- SCARS priority 0 is the kernel's level: the alarm and PendSV. A
  handler at interrupt priority 0 shares it.
- `Some(t)` as the threshold writes BASEPRI for hardware priority
  `15 - t`, which masks SCARS priority `t` and below, the service call and
  the alarm included. `None` writes 0, which masks nothing.
- `MAX_INTERRUPT_NUMBER` is 97, which covers the IRQ numbers of both
  chips.

SVCall keeps hardware priority 0, which no BASEPRI value masks: a thread
inside an interrupt-ceiling section takes its syscalls. No interrupt
line preempts a syscall's kernel work.

## Limitations

- **Interrupt masking and the clock.** The clock's high word counts in
  hardware: masking interrupts for any length leaves `clock_ticks`
  correct. The kernel alarm runs once the masking ends.
- **Thread stacks.** `MIN_STACK_SIZE` is 32 bytes, the basic exception
  frame `Context::init` writes below a new thread's stack pointer. The
  lowest 128 bytes of each `Stack` are its guard (`STACK_GUARD_SIZE` is
  `Some(128)`), one MPU region, and stacks are 128-byte aligned, the
  alignment of that region. An exception frame, 104 bytes with
  floating-point state, that does not fit above the guard stacks into it.
  Built without the FPU, the guard and the alignment are 32 bytes, a
  basic frame's size. An access to the guard raises MemManage, with
  `MSTKERR` in CFSR for an exception's stacking or `DACCVIOL` and the
  address in MMFAR for a load or store. A function's stack frame larger
  than the guard can write below it without an access to it.
- **MPU regions.** The core disables every region but the guards' when
  it starts its first thread. An application configures its regions
  from `init` on, below the two highest; the guards override them over
  their bytes. The context switch leaves `MPU_RNR` as it found it, and
  contexts that program the MPU serialize their accesses to RNR and the
  region registers among themselves.
- **FPU.** A thread that has used the FPU switches with an extended
  frame: the exception entry stacks s0–s15 and FPSCR lazily, and the
  context switch saves s16–s31 into the thread's context.
- **Interrupt stack.** Handlers run on the main stack, from
  `_stack_start`, the top of RAM, down to its guard, the 256 bytes from
  `_stack_end` up, aligned to 256. `SCARS_ISR_STACK_SIZE` sets the
  stack's bytes above the guard, rounded up to a multiple of 16, 4096
  unset, and the link fails when the stack and its guard overlap `.bss`,
  `.data` or `.uninit`. A heap at cortex-m-rt's `heap_start()`, the end
  of `.uninit`, takes the RAM below the guard. An access to the guard
  raises MemManage; HardFault and NMI run on the default memory map and
  stack into it. A fault on the main stack with `MSTKERR` or `STKERR` in
  CFSR, or `DACCVIOL` with MMFAR in the guard and the fault's frame less
  than 256 bytes above the guard, runs the kernel's fault path from the
  top of the main stack, the interrupted handlers' frames discarded;
  every other fault runs below its frame. A frame larger than the guard
  can write below it without an access to it.
- **Idle stack.** The kernel's idle thread runs `#[scars::init]` on its
  own stack of 1 KiB; `SCARS_IDLE_STACK_SIZE` sets its size in bytes.

## Memory

| Layout | FLASH | RAM |
| --- | --- | --- |
| `memory-f429.x` | `0x08000000`, 1 MiB | `0x20000000`, 128 KiB |
| `memory-f446.x` | `0x08000000`, 512 KiB | `0x20000000`, 128 KiB |
| `memory-f429-ram.x` | `0x20000000`, 168 KiB | `0x2002A000`, 24 KiB |

`build.rs` copies the chip's layout to `memory.x` in `OUT_DIR`, which
cortex-m-rt's `link.x` includes. `SCARS_MEMORY=ram` selects the STM32F429
layout of an image a debugger loads into its 192 KiB of contiguous SRAM:
the code at the bottom, data, bss and the interrupt stack in the top
24 KiB. The STM32F446 has no RAM layout, and its build fails under
`SCARS_MEMORY=ram`. The F429 flash layout leaves SRAM3 (`0x20020000`,
64 KiB) and the CCM RAM to the application.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its own
on its link search path, defining `FLASH` and `RAM`. A `memory.x` that
sets `_stack_end` places the main stack's guard there, a multiple of 256
below `_stack_start`, and the link fails under `SCARS_ISR_STACK_SIZE`,
which places the guard too. One that sets `_stack_start` alone moves the
main stack, its guard the stack's size below `_stack_start`.

## Configuration

- **Board manifest.** `features = ["chip-stm32f429"]` or
  `["chip-stm32f446"]`, `[linker] script = "scars-khal.x"`
  (`default.lds`, which `build.rs` installs under that name on the link
  search path, and which includes `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m4"]` on `thumbv7em-none-eabihf`.
  `ram = true` (the F429) runs the tests from RAM.
- **Clock tree.** `init` first calls `_scars_configure_clocks`, which
  brings up the clock tree and returns its `ClockFrequencies`. The
  default, `configure_default_clocks`, starts the 8 MHz HSE crystal
  oscillator and runs SYSCLK at 180 MHz from the PLL (M = 8, N = 360,
  P = 2), with AHB at 180 MHz, APB1 at 45 MHz (its timers at 90 MHz) and
  APB2 at 90 MHz, at voltage scale 1 with over-drive and 5 flash wait
  states, with the ART accelerator's prefetch, instruction cache and data
  cache on. It waits for HSE ready without bound. A board with another
  oscillator or speed replaces it with a function under
  `#[scars::configure_clocks]`, which owns RCC, PWR and FLASH, runs
  before the kernel starts and reports the frequencies it set.
- **Tick rate.** `SCARS_TIMER_FREQ_HZ` in the build environment (the
  board manifest's `[env]`, or the application's `.cargo/config.toml`)
  sets `TIMER_FREQ_HZ`; a value that is not a positive decimal number
  fails to compile. `init` raises `ClockError::TimerClock` when the APB1
  timer clock is not a multiple of it, or the divider is past TIM2's
  16-bit prescaler.
- **Debug probe.** The probe-rs runner passes `--no-catch-hardfault`, so
  the kernel reports a HardFault.
