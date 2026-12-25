# scars-khal-stm32h7

The SCARS kernel HAL (KHAL) for the STM32H743 and STM32H753, one
Cortex-M7 core with a double-precision FPU, built on `scars-arch-cortex-m`.
The `nucleo-h753zi` board runs it on an STM32H753ZI (`chip-stm32h753v`),
the `cube-orange` board on an STM32H743 behind a resident ArduPilot
bootloader (`chip-stm32h743v`). Each `chip-*` feature of the `scars` crate
turns on `khal-stm32h7` and selects the chip's PAC.

## Kernel resources

| Resource | Use |
| --- | --- |
| TIM2 (32-bit) | Low word of the monotonic clock; its CC1 compare is the kernel alarm |
| TIM3 (16-bit) | Bits 32 to 47 of the clock, counting TIM2's update events; its CCR1 holds the alarm's high word |
| TIM2 interrupt line | The kernel alarm, at SCARS priority 0. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::InterruptReserved` |
| PendSV | The service call, at the lowest hardware priority (`0xFF`) |
| SVCall | Syscalls, at hardware priority 0 |
| BASEPRI | The interrupt threshold |
| PRIMASK | The local lock, and the masking `set_wakeup` holds outside its count |
| HardFault | Reported through the kernel's fault path and the fault hook, with the registers the core stacked and the fault status registers |
| MemManage, BusFault, UsageFault | Reported as HardFault is; `init` disables these handlers, and the core enables them with the trap on division by zero (CCR's `DIV_0_TRP`) when it starts its first thread. A fault before that, under PRIMASK, in a priority-0 handler or during another fault escalates to HardFault |
| SysTick, NMI, DebugMonitor | Defined by the arch crate as an endless loop; `init` stops SysTick |
| MPU | The stack guards in the two highest regions, without access, privileged or not, or execution: the highest over the 128 bytes at the low end of the running thread's stack, 32 built without the FPU, which the context switch moves; the next over the main stack's lowest 256 bytes, from `_stack_end` up. The core enables the MPU with `PRIVDEFENA` when it starts its first thread |
| RCC | Clock tree and Sleep-mode clock enables, set at `init` (see Configuration) |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |

The `critical-section` implementation (`scars_khal::critical_section_impl!`)
takes the local lock. defmt-rtt and the PAC's `Peripherals::take` run
under it with interrupts masked.

`portable-atomic` takes `unsafe-assume-single-core`: its 64-bit atomics
mask interrupts around each operation. A build that also turns on its
`critical-section` feature fails to compile.

## Clock and alarm

TIM2 counts at `TIMER_FREQ_HZ`, 1 MHz unless the build sets it,
prescaled from the APB1 timer clock (200 MHz on the default clock tree). TIM2's update event is its trigger output, which the H7
trigger map routes to TIM3's ITR1, and TIM3 counts it in external clock
mode 1: the two form a 48-bit counter in hardware. `clock_ticks` reads
TIM3, TIM2 and TIM3 again, and repeats on a TIM3 change. The clock wraps
to 0 after 2^48 ticks, about 8.9 years.

`set_wakeup` holds a target past the counter's last tick, `2^48 - 1`, at
that tick, and writes the target's low word to TIM2 CCR1 and bits 32 to
47 to TIM3 CCR1. A TIM2 match raises the TIM2 interrupt, whose handler
compares TIM3's count with TIM3 CCR1, unsigned, and returns while the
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
- `MAX_INTERRUPT_NUMBER` is 168, which covers the STM32H753's IRQ
  numbers.

SVCall keeps hardware priority 0, which no BASEPRI value masks: a thread
inside an interrupt-ceiling section takes its syscalls. No interrupt
line preempts a syscall's kernel work.

## Limitations

- **Interrupt masking and the clock.** The clock's high word counts in
  hardware: masking interrupts for any length leaves `clock_ticks`
  correct. The kernel alarm runs once the masking ends.
- **Clock range.** After 2^48 ticks, about 8.9 years of uptime,
  `Instant::now()` returns to 0.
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
- **FPU.** A thread that has used the FPU switches with an extended
  frame: the exception entry stacks s0–s15 and FPSCR lazily, and the
  context switch saves s16–s31 into the thread's context.
- **Caches and MPU.** `init` enables the instruction and data caches; a
  cache a bootloader enabled stays as it is. The debug probe's data
  accesses look up the data cache. DMA does not: an application whose
  DMA reaches the AXI SRAM cleans and invalidates its buffers' cache
  lines, or places the buffers in DTCM, which is not cached.
  `__pre_init` disables the MPU. The core disables every region but the
  stack guards' and enables the MPU when it starts its first thread. An
  application configures its regions from `init` on, below the two
  highest; the guards override them over their bytes. The context
  switch leaves `MPU_RNR` as it found it, and contexts that program the
  MPU serialize their accesses to RNR and the region registers among
  themselves.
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

`build.rs` writes `memory.x` to `OUT_DIR`:

| Layout | FLASH | RAM |
| --- | --- | --- |
| Default | `SCARS_STM32H7_FLASH_ORIGIN`, `SCARS_STM32H7_FLASH_LENGTH` (`0x08000000`, 2 MiB) | AXI SRAM, `0x24000000`, 512 KiB |
| `SCARS_MEMORY=ram` | AXI SRAM, `0x24000000`, 448 KiB | AXI SRAM, `0x24070000`, 64 KiB |

The RAM layout is that of an image a debugger loads into the AXI SRAM:
the code at the bottom, data, bss and the interrupt stack in the top
64 KiB. DTCM, SRAM1 to SRAM4 and the backup SRAM are left to the
application. cortex-m-rt's `set-vtor` feature points VTOR at the image's
vector table at reset, so an image linked behind a bootloader takes its
own vectors.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its own
on its link search path, defining `FLASH` and `RAM`. A `memory.x` that
sets `_stack_end` places the main stack's guard there, a multiple of 256
below `_stack_start`, and the link fails under `SCARS_ISR_STACK_SIZE`,
which places the guard too. One that sets `_stack_start` alone moves the
main stack, its guard the stack's size below `_stack_start`.

## Entry from a bootloader

`__pre_init` and `init` return the core and the clocks to the state the
kernel runs on, whatever a resident bootloader left:

- `__pre_init`, ahead of the RAM initialization, clears CONTROL (the main
  stack in thread mode, no FP context) and disables the MPU.
- `init` stops and unpends SysTick, unpends PendSV, disables and unpends
  every NVIC line, sets every system handler to priority 0 with no
  priority grouping, disables the configurable fault handlers, clears the
  CCR traps, the Sleep-mode bits of SCR and a pending lazy FP save, and
  clears BASEPRI, PRIMASK and FAULTMASK.
- `init` resets TIM2 and TIM3 through RCC, and writes the Sleep-mode
  peripheral clock enables (`RCC_*LPENR`) to their reset values, so an
  enabled peripheral stays clocked through the idle `wfi`.

## Configuration

- **Board manifest.** `features = ["chip-stm32h753v"]` or
  `["chip-stm32h743v"]`, `[linker] script = "scars-khal.x"`
  (`default.lds`, which `build.rs` installs under that name on the link
  search path, and which includes `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m7"]` on `thumbv7em-none-eabihf`.
  `ram = true` (`nucleo-h753zi`) runs the tests from RAM.
- **Flash behind a bootloader.** `[env]`
  `SCARS_STM32H7_FLASH_ORIGIN` and `SCARS_STM32H7_FLASH_LENGTH` link the
  image behind it; `cube-orange` sets `0x08020000` and `1920K`.
- **Clock tree.** `init` moves SYSCLK to the 64 MHz HSI with every
  prescaler at /1 and stops PLL1 to PLL3 and the HSE, whatever a
  bootloader left, and then calls `_scars_configure_clocks`, which
  brings up the clock tree from there and returns its
  `ClockFrequencies`. The default, `configure_default_clocks`, writes the
  LDO supply configuration where no earlier write locked it, sets
  voltage scale 1 and 2 flash wait states, and runs SYSCLK at 400 MHz
  from PLL1 on HSI (/4, x50, /2): the core at 400 MHz, the AXI and AHB
  buses at 200 MHz, the APB buses at 100 MHz and the APB1 timers at
  200 MHz. 400 MHz is the highest SYSCLK at voltage scale 1 on both
  silicon revisions. The HSE is not used. A board with another
  oscillator, supply or speed replaces it with a function under
  `#[scars::configure_clocks]`, which owns RCC, PWR and FLASH, runs
  before the kernel starts and reports the frequencies it set. The
  supply configuration takes one write after power-on.
- **Tick rate.** `SCARS_TIMER_FREQ_HZ` in the build environment (the
  board manifest's `[env]`, or the application's `.cargo/config.toml`)
  sets `TIMER_FREQ_HZ`; a value that is not a positive decimal number
  fails to compile. `init` raises `ClockError::TimerClock` when the APB1 timer clock
  is not a multiple of it, or the divider is past TIM2's 16-bit prescaler.
- **Debug probe.** The probe-rs runner passes `--no-catch-hardfault`, so
  the kernel reports a HardFault.
