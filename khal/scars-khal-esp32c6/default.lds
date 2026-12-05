INCLUDE scars.x
INCLUDE memory.x
INCLUDE defmt.x

# The image the ROM bootloader loads must carry exactly two flash-mapped
# segments -- one data, one instruction -- so `.rodata` and `.text` get a
# program header each. `.data` and `.bss` live in SRAM; the bootloader
# copies `.data` out of the image, so startup only has to zero `.bss`.
PHDRS
{
  rodata PT_LOAD;
  text PT_LOAD;
  data PT_LOAD;
  bss PT_LOAD;
}

# ISR_STACK_SIZE: `SCARS_ISR_STACK_SIZE` in the build environment,
# 4 KiB unset.
INCLUDE scars-isr-stack.x

# Absolute address of the interrupt priority threshold register the
# trap handler saves and restores across context switches. On this chip
# it is PLIC_MX.mxint_thresh, at PLIC_MX base 0x20001000 + 0x90.
PROVIDE(_int_threshold_addr = 0x20001090);

SECTIONS
{
  # First mapped segment. The app descriptor has to be the very first
  # thing in it, at image offset 0x20, or the bootloader rejects the
  # partition as not bootable.
  .rodata : ALIGN(4) {
    PROVIDE(_rodata_start = .);
    KEEP(*(.flash.appdesc))
    *(.srodata .srodata.*)
    *(.rodata .rodata.*)
    PROVIDE(_rodata_end = .);
    . = ALIGN(4);
  } >rom :rodata

  # Second mapped segment, on its own 64 KiB MMU page: the image builder
  # merges address-adjacent segments, and the bootloader asserts on an
  # image with fewer than two mapped segments (`rom_index == 2` in
  # `unpack_load_app`) and never starts it.
  .text : ALIGN(0x10000) {
    PROVIDE(_text_start = .);
    *(.text.init) *(.text .text.*)
    PROVIDE(_text_end = .);
    PROVIDE(main = abort);
    . = ALIGN(4);
  } >rom :text

  .data : ALIGN(16) {
    PROVIDE(_data_start = .);
    *(.sdata .sdata.*) *(.data .data.*)
    PROVIDE(_data_end = .);
    . = ALIGN(16);
  } >ram AT>ram :data

  # `gp` addresses the small-data area, so it has to sit in SRAM rather
  # than in the mapped region the code was linked from.
  PROVIDE(_global_pointer = _data_start + 0x800);

  .bss : {
    PROVIDE(_isr_stack_start = .);
    . = . + ISR_STACK_SIZE + 16;
    . = ALIGN(16);
    PROVIDE(_isr_stack_end = .);

    PROVIDE(_bss_start = .);
    *(.tasks .tasks.*)
    *(.sbss .sbss.*) *(.bss .bss.*)
    PROVIDE(_bss_end = .);
    . = ALIGN(16);
  } >ram :bss

  # Placed explicitly rather than left as an orphan: the linker may put an
  # orphan in either region, which makes placement depend on unrelated code
  # size. It goes after `.bss` so an unloaded section never begins a loaded
  # segment.
  .uninit.defmt-rtt.BUFFER (NOLOAD) : ALIGN(4) {
    *(.uninit.defmt-rtt.BUFFER .uninit.defmt-rtt.BUFFER.*)
  } >ram :bss

  # Unwind tables are never consulted; keep them out of the image.
  /DISCARD/ : { *(.eh_frame) *(.eh_frame_hdr) }

  PROVIDE(_memory_start = ORIGIN(ram));
  PROVIDE(_memory_end = ORIGIN(ram) + LENGTH(ram));
}
