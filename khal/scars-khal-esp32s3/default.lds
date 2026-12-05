INCLUDE scars.x
INCLUDE memory.x
INCLUDE defmt.x

ENTRY(_start)

# The image the second-stage bootloader loads carries two flash-mapped
# segments -- `.rodata` on the data cache bus, `.text` on the instruction
# cache bus -- and `.iram_text` and `.data` in SRAM, each under a program
# header of its own. The bootloader copies `.iram_text` and `.data` out of
# the image; startup zeroes `.bss`.
PHDRS
{
  rodata PT_LOAD;
  text PT_LOAD;
  iram PT_LOAD;
  data PT_LOAD;
  bss PT_LOAD;
}

# The ISR stack of each core, which its traps from threads run on, and
# on core 0 the stack of startup and the kernel's initialization.
# ISR_STACK_SIZE and CORE1_ISR_STACK_SIZE: `SCARS_ISR_STACK_SIZE` in
# the build environment, 8 KiB unset.
INCLUDE scars-isr-stack.x

SECTIONS
{
  # First mapped segment. The app descriptor has to be the very first
  # thing in it, at image offset 0x20, or the bootloader rejects the
  # partition as not bootable.
  .rodata : ALIGN(4) {
    PROVIDE(_rodata_start = .);
    KEEP(*(.flash.appdesc))
    *(.rodata .rodata.*)
    PROVIDE(_rodata_end = .);
    . = ALIGN(4);
  } >drom :rodata

  # Code in SRAM, which instruction fetches reach without the cache: the
  # vector table, which opens it at VECBASE's 1 KiB aligned base, the trap
  # entry and exit every interrupt and window exception runs, and the
  # startup code. The bootloader leaves the instruction cache
  # unconfigured, and a fetch through it returns no code until
  # `rom_config_instruction_cache_mode` has run. Every `l32r` loads a
  # literal at a lower address, so the literals go ahead of the code.
  # Placed ahead of `.text`, whose patterns would take these literals.
  .iram_text : ALIGN(1024) {
    KEEP(*(.scars_vectors))
    *(.literal.scars_trap .scars_trap.literal .literal.iram0.text .literal.iram0.text.* .iram0.literal .iram0.literal.*)
    *(.scars_trap)
    *(.iram0.text .iram0.text.*)
    . = ALIGN(4);
  } >iram :iram

  # Second mapped segment. The instruction and data cache buses share the
  # flash MMU's entries, indexed by the 64 KiB page's offset from each
  # bus's base, so `.text` starts on the first page past the ones
  # `.rodata` maps. The literals go ahead of the code.
  .text 0x42000000 + ALIGN(_rodata_end - 0x3C000000, 0x10000) : {
    PROVIDE(_text_start = .);
    *(.literal .literal.*)
    *(.text .text.*)
    PROVIDE(_text_end = .);
    PROVIDE(main = abort);
    . = ALIGN(4);
  } >irom :text

  .data : ALIGN(16) {
    PROVIDE(_data_start = .);
    *(.data .data.*)
    PROVIDE(_data_end = .);
    . = ALIGN(16);
  } >dram AT>dram :data

  .bss (NOLOAD) : ALIGN(16) {
    PROVIDE(_isr_stack_start = .);
    . = . + ISR_STACK_SIZE;
    . = ALIGN(16);
    PROVIDE(_isr_stack_end = .);

    PROVIDE(_core1_isr_stack_start = .);
    . = . + CORE1_ISR_STACK_SIZE;
    . = ALIGN(16);
    PROVIDE(_core1_isr_stack_end = .);

    PROVIDE(_bss_start = .);
    *(.bss .bss.*)
    *(COMMON)
    . = ALIGN(4);
    PROVIDE(_bss_end = .);
    . = ALIGN(16);
  } >dram :bss

  # Placed explicitly: the linker may put an orphan in either region,
  # which makes placement depend on unrelated code size. It goes after
  # `.bss` so an unloaded section never begins a loaded segment.
  .uninit.defmt-rtt.BUFFER (NOLOAD) : ALIGN(4) {
    *(.uninit.defmt-rtt.BUFFER .uninit.defmt-rtt.BUFFER.*)
  } >dram :bss

  # Unwind tables are never consulted; keep them out of the image.
  /DISCARD/ : { *(.eh_frame) *(.eh_frame_hdr) *(.xt.prop .xt.prop.*) *(.xt.lit .xt.lit.*) }

  PROVIDE(_memory_start = ORIGIN(dram));
  PROVIDE(_memory_end = ORIGIN(dram) + LENGTH(dram));
}

# The second-stage bootloader runs from the SRAM above this address while
# it loads the image, and rejects a segment that reaches it.
ASSERT(_data_end <= 0x3FCDB700, "scars-khal-esp32s3: .data reaches the bootloader's SRAM")
