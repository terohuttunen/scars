# scars-khal-rp2350

The SCARS kernel HAL (KHAL) for the RP2350's two Cortex-M33 cores, used by
the `pico-2` and `fruit-jam` boards.

## Locks

`InterruptController` provides the local lock, which masks interrupts on
the calling core alone, and `CoreController` the global lock, which
excludes the other core. The kernel's spin locks and the
`critical-section` implementation take both, so they exclude each other
across the cores.

### Local lock

`acquire_local_lock` and `release_local_lock` set and clear PRIMASK on the
calling core, counting the nesting per core (`LOCAL_LOCK_DEPTH`, indexed
by `SIO.CPUID`, through `scars_arch_cortex_m::nvic::acquire_local_lock`).
The outermost acquisition saves whether interrupts were enabled; the last
release restores that state, in whatever order the pairs close. The lock
holds off that core's interrupts and its PendSV; the other core keeps
running. The kernel's interrupt locks, spin locks and preempt-lock
release, the `critical-section` implementation and the khal's own
register updates all take it, so they share one count per core.

### Global lock

`acquire_global_lock`, `try_acquire_global_lock` and `release_global_lock`
(`src/global_lock.rs`) are one lock for the chip, re-entrant on the holding
core. They are `unsafe`: every caller holds the local lock from before its
acquisition until after the matching release, and pairs each release with
an acquisition on the same core.

- **Acquire** claims `OWNER` by compare-exchange from `UNOWNED` to the
  core's `SIO.CPUID`, spinning while the other core holds it, and counts
  the acquisition in `DEPTH`. A core that finds its own id in `OWNER`
  holds the lock already and only counts.
- **Try-acquire** claims or counts as acquire does, and returns `false`
  without spinning while the other core holds the lock.
- **Release** uncounts one acquisition; the outermost stores `UNOWNED`.

The claim is `Acquire` and the release `Release`, so the holder's accesses
are ordered between them on both cores. `OWNER` is in SRAM, where the bus
fabric's global exclusive monitor makes the M33's exclusive accesses atomic
across the cores; no SIO hardware spinlock is claimed.

### Users of the global lock

- **Kernel spin locks** (`scars::sync::SpinLock`): takes the local lock,
  then the global lock. The instance's flag detects a second acquisition
  of the same spin lock on one core.
- **`critical-section`** (registered in `src/lib.rs` by
  `scars_khal::critical_section_impl!(RP2350)`): takes the local lock,
  then the global lock; release gives both back in reverse. Sections nest
  in the local lock's count and the global lock's depth, so a kernel guard
  taken inside a section and dropped after it keeps interrupts masked
  until its own release. The restore token is `()`. The crates that share
  state between the cores through it: `defmt-rtt` (the logger, taken for
  each frame, so both cores print), `portable-atomic` (the 64-bit atomics,
  which the M33 has no exclusive instructions for), `rp235x-pac`
  (`Peripherals::take`), and application code.

A core waiting for the global lock spins with its interrupts masked for as
long as the other core holds it: a spin-lock section, a defmt frame, or one
64-bit atomic operation. Every holder serializes with every other, since
the lock is one for the chip. With the kernel's `execution-time` feature,
the accounting at every interrupt boundary is a 64-bit atomic, so an
interrupt entry on one core can wait for a frame the other core is
printing.

### Dependency configuration

- `cortex-m` without `critical-section-single-core`, here and in
  `scars-arch-cortex-m`: that feature registers a second, single-core
  implementation.
- `critical-section` without a restore-state feature: the token is `()`.

`scars/tests/cross_core_print.rs` prints from a thread on each core at the
same time.
