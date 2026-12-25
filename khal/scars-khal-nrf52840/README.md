# scars-khal-nrf52840

The SCARS kernel HAL (KHAL) for the nRF52840, one Cortex-M4F core, built
on `scars-arch-cortex-m`. The `nrf52840-dk` board runs it on the nRF52840
DK (`chip-nrf52840`, which turns on `khal-nrf52840` in the `scars` crate).

## Kernel resources

| Resource | Use |
| --- | --- |
| TIMER1 (32-bit) | Ticks of the monotonic clock; its COMPARE[0] is the kernel alarm, COMPARE[2] at 0 and COMPARE[3] at 2^31 mark its wraps and half-wraps, and CC[1] takes the count's captures |
| TIMER2 (32-bit, counter mode) | Count of TIMER1's half-wraps; CC[0] takes its captures |
| PPI channels 18 and 19 | TIMER1's COMPARE[2] and COMPARE[3] to TIMER2's COUNT task |
| TIMER1 interrupt line | The kernel alarm, at SCARS priority 0. Listed in `KERNEL_INTERRUPTS`: attaching a handler to it raises `RuntimeError::InterruptReserved` |
| PendSV | The service call, at the lowest hardware priority (`0xFF`) |
| SVCall | Syscalls, at hardware priority 0, its reset value |
| BASEPRI | The interrupt threshold |
| PRIMASK | The local lock, and the masking `clock_ticks` and `set_wakeup` hold outside its count |
| HardFault | Reported through the kernel's fault path and the fault hook, with the registers the core stacked and the fault status registers |
| MemManage, BusFault, UsageFault | Reported as HardFault is; enabled with the trap on division by zero (CCR's `DIV_0_TRP`) when the core starts its first thread. A fault before that, under PRIMASK, in a priority-0 handler or during another fault escalates to HardFault |
| SysTick, NMI, DebugMonitor | Defined by the arch crate as an endless loop; the kernel does not use SysTick |
| MPU | The stack guards in the two highest regions, without access, privileged or not, or execution: the highest over the 128 bytes at the low end of the running thread's stack, 32 built without the FPU, which the context switch moves; the next over the main stack's lowest 256 bytes, from `_stack_end` up. The core enables the MPU with `PRIVDEFENA` when it starts its first thread |
| CLOCK | HFCLK on the 32 MHz crystal oscillator, started by the default clock tree at `init` (see Configuration) |
| NVMC | The flash instruction cache, enabled at `init`, and the write of UICR.APPROTECT (see Debug access) |
| RTT | defmt output (`defmt-rtt`), the channel `println!` and the test framework write to |

The `critical-section` implementation (`scars_khal::critical_section_impl!`)
takes the local lock. defmt-rtt runs under it with interrupts masked. The
PAC's `Peripherals::take` masks interrupts through
`cortex_m::interrupt::free`, outside the local lock's count.

`portable-atomic` takes `unsafe-assume-single-core`: its 64-bit atomics,
the alarm target among them, mask interrupts around each operation. A
build that also turns on its `critical-section` feature fails to compile.

## Clock and alarm

TIMER1 counts at `TIMER_FREQ_HZ`, 1 MHz unless the build sets it, which
PRESCALER divides by a power of two from PCLK16M, the TIMERs' base clock,
at the frequency `ClockFrequencies` reports. A COMPARE event
fires when the count steps onto its CC value: COMPARE[2] at TIMER1's wrap
to 0 and COMPARE[3] at 2^31. PPI channels 18 and 19 route both to TIMER2's
COUNT task, so TIMER2 counts TIMER1's half-wraps in hardware: an even
count puts TIMER1 in the lower half of its range, an odd one in the upper
half. Together they form a 63-bit counter, which wraps to 0 after 2^63
ticks.

`clock_ticks` captures TIMER2, then TIMER1, with interrupts masked. The
half-wrap count is `halves`, TIMER1's count `count`, and the tick
`halves × 2^31 + (count XOR (halves & 1) × 2^31)`. TIMER2 counts a
half-wrap through PPI cycles after TIMER1 steps past it. A pair of
captures in that window reads a `count` in the other half than `halves`
names, and the XOR adds the half-wrap TIMER2 has not yet counted.

`set_wakeup` holds a target past the counter's last tick, `2^63 - 1`, at
that tick, stores it in `WAKEUP_TARGET` and writes its low 32 bits to
TIMER1 CC[0]. TIMER1 matches them once in each 2^32-tick wrap. A match
runs the kernel alarm once the 63-bit clock has reached the target, and
returns otherwise. A target the clock has reached by the end of
`set_wakeup`, its current tick included, gets the TIMER1 interrupt
pended in the NVIC.

## Interrupts and priorities

The NVIC has 3 priority bits, 8 hardware levels. SCARS priority `p` is
hardware priority `7 - p`, for `p` from 0 to `MAX_INTERRUPT_PRIORITY`, 6.
Hardware priority 0 is not a SCARS priority: BASEPRI cannot mask it.

- SCARS priority 0 is the kernel's level: TIMER1 and PendSV. A handler at
  interrupt priority 0 shares it.
- `Some(t)` as the threshold writes BASEPRI for hardware priority
  `7 - t`, which masks SCARS priority `t` and below, the service call and
  TIMER1 included. `None` writes 0, which masks nothing.
- `MAX_INTERRUPT_NUMBER` is 47, SPIM3's IRQ number, the highest.

SVCall keeps hardware priority 0, which no BASEPRI value masks: a thread
inside an interrupt-ceiling section takes its syscalls. No interrupt
line preempts a syscall's kernel work.

## Limitations

- **Interrupt masking and the clock.** The counter counts in hardware:
  masking interrupts for any length leaves `clock_ticks` correct. The
  kernel alarm runs once the masking ends.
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
- **Power.** TIMER1 and the crystal oscillator run while the core sleeps
  in the idle thread's `wfi`.

## Memory

| Layout | FLASH | RAM |
| --- | --- | --- |
| `memory-nrf52840.x` | `0x00000000`, 1 MiB | `0x20000000`, 256 KiB |
| `memory-nrf52840-ram.x` | `0x20000000`, 192 KiB | `0x20030000`, 64 KiB |

`build.rs` copies the layout to `memory.x` in `OUT_DIR`, which
cortex-m-rt's `link.x` includes. `SCARS_MEMORY=ram` selects the layout of
an image a debugger loads into RAM: the code at the bottom, data, bss and
the interrupt stack in the top 64 KiB. probe-rs loads it and starts it
from its vector table there, and the core fetches its code from RAM
through the system bus.

`SCARS_MEMORY=app` installs no `memory.x`: the application puts its own
on its link search path, defining `FLASH` and `RAM`. A `memory.x` that
sets `_stack_end` places the main stack's guard there, a multiple of 256
below `_stack_start`, and the link fails under `SCARS_ISR_STACK_SIZE`,
which places the guard too. One that sets `_stack_start` alone moves the
main stack, its guard the stack's size below `_stack_start`.

## Debug access

A chip of build code F or later (FICR.INFO.VARIANT `AAF0` and up) closes
its debug access port at every hard reset (pin, power-on, brownout,
watchdog, wake from System OFF) unless UICR.APPROTECT holds `HwDisabled`
and the firmware writes `SwDisable` to APPROTECT.DISABLE. A soft reset
keeps APPROTECT.DISABLE, and with it the port's state. `init` keeps the
port open on such a chip:

- An erased UICR.APPROTECT is written to `HwDisabled` through NVMC, which
  the next reset of any kind loads.
- APPROTECT.DISABLE is written to `SwDisable` at every boot.
- A UICR.APPROTECT that holds another value stays: a protected chip stays
  protected.

A chip of an earlier build code keeps the port open unless UICR.APPROTECT
enables the protection, and `init` writes neither register. A chip whose
port is closed takes `probe-rs erase --allow-erase-all`, which erases
flash and UICR and opens the port until the next hard reset. A run from
RAM leaves flash as it is: after an erase, a hard reset closes the port
again until flash holds an image that opens it.

## Configuration

- **Board manifest.** `features = ["chip-nrf52840"]`,
  `[linker] script = "scars-khal.x"` (`default.lds`, which `build.rs`
  installs under that name on the link search path, and which includes
  `scars.x`, `link.x` and `defmt.x`), and
  `rustflags = ["-Ctarget-cpu=cortex-m4"]` on `thumbv7em-none-eabihf`.
  `ram = true` runs the tests from RAM.
- **Clock tree.** `init` calls `_scars_configure_clocks`, which brings up
  the clock tree and returns its `ClockFrequencies`. The default,
  `configure_default_clocks`, starts the 32 MHz crystal oscillator and
  waits for it without bound; HFCLK, and with it PCLK16M, runs from the
  crystal from then on. The core runs at 64 MHz and PCLK16M at 16 MHz on
  either HFCLK source. A board that keeps HFCLK on the internal
  oscillator, or brings up more of CLOCK, replaces it with a function
  under `#[scars::configure_clocks]`, which owns CLOCK, runs before the
  kernel starts and reports PCLK16M's frequency.
- **Tick rate.** `SCARS_TIMER_FREQ_HZ` in the build environment (the
  board manifest's `[env]`, or the application's `.cargo/config.toml`)
  sets `TIMER_FREQ_HZ`; a value that is not a positive decimal number
  fails to compile. `init` raises `ClockError::TimerClock` when PCLK16M is
  not a multiple of it or the divider is past 512, and
  `ClockError::TimerPrescaler` when the divider is not a power of two. A
  rate of 1 MHz or below runs TIMER1 from PCLK1M, a higher one from
  PCLK16M.
- **Debug probe.** The nRF52840 DK's on-board J-Link, through probe-rs.
  The runner passes `--no-catch-hardfault`, so the kernel reports a
  HardFault. Without UICR.PSELRESET, P0.18 is a GPIO and the probe's
  reset line reaches no reset pin, so the runner does not pass
  `--connect-under-reset`.
