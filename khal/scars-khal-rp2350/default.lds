/* `_stext` must be set BEFORE `INCLUDE link.x` so that cortex-m-rt's
 * `PROVIDE(_stext = ADDR(.vector_table) + SIZEOF(.vector_table))` sees
 * the symbol as defined and no-ops. memory.x is included from inside
 * link.x, so we can't reference ORIGIN(FLASH) here — hardcode the Pico 2
 * flash base + space for vector table (≤0x110) and .start_block (0x14),
 * rounded to 0x140 for slack. */
_stext = 0x10000140;

INCLUDE scars.x
INCLUDE link.x
INCLUDE defmt.x

/* ── ISR stack layout ────────────────────────────────────────────────
 *
 * Top of RAM holds two MSP regions, one per core, each of
 * `_core0_isr_stack_size` or `_core1_isr_stack_size` bytes above a
 * 256-byte guard (`MAIN_STACK_GUARD_SIZE` of `scars-arch-cortex-m`):
 * the core's `MSPLIM` lies at the guard's top, and HardFault stacks
 * into the guard past the limit. The `PROVIDE`s of `scars-isr-stack.x`
 * set both sizes to `SCARS_ISR_STACK_SIZE` in the build environment,
 * 1 KiB unset; a `--defsym` in the rustflags overrides either. Each
 * region's low end is aligned to 8 bytes, as `MSPLIM` requires.
 *
 * Core 0's region sits at the top of RAM, from cortex-m-rt's
 * `_stack_start = _ram_end` down to `_stack_end`, its low end. The
 * assignment to `_stack_end` overrides cortex-m-rt's `PROVIDE`.
 *
 * Core 1's region sits directly below core 0's, from
 * `_core1_stack_top = _stack_end` down to `_core1_stack_bottom`.
 * `multicore::launch_core1` hands `_core1_stack_top` to the boot-ROM
 * hand-off as core 1's initial SP.
 *
 * Layout (high address at top):
 *     _stack_start (= _ram_end)        ← cortex-m-rt default
 *     ↓ core 0 boot/ISR stack ↓        (_core0_isr_stack_size bytes)
 *     core 0 guard                     (256 bytes)
 *     _stack_end = _core1_stack_top
 *     ↓ core 1 ISR stack ↓             (_core1_isr_stack_size bytes)
 *     core 1 guard                     (256 bytes)
 *     _core1_stack_bottom
 *     …
 *     __euninit                         ← top of .uninit
 *
 * The assert below catches the case where the configured sizes don't
 * leave room for .bss/.data/.uninit. */
INCLUDE scars-isr-stack.x
_stack_end          = ((ORIGIN(RAM) + LENGTH(RAM)) - _core0_isr_stack_size - 256) & ~7;
_core1_stack_top    = _stack_end;
_core1_stack_bottom = (_core1_stack_top - _core1_isr_stack_size - 256) & ~7;

ASSERT(_core1_stack_bottom >= __euninit, "
ERROR(scars-khal-rp2350): _core0_isr_stack_size + _core1_isr_stack_size
and their guards exceed available RAM after .bss/.data/.uninit. Shrink
one of the ISR stack sizes (`SCARS_ISR_STACK_SIZE`, or e.g.
`--defsym=_core1_isr_stack_size=512`) or move data out of RAM.");

/* RP2350 boot ROM scans the first 4 KiB of flash for an Image Definition
 * block (BLOCK_MARKER_START word). Place `.start_block` immediately after
 * the cortex-m-rt vector table — well within that window. */
SECTIONS {
    .start_block : ALIGN(4)
    {
        KEEP(*(.start_block));
    } > FLASH
} INSERT AFTER .vector_table;
