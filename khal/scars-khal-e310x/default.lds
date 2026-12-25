INCLUDE scars.x
INCLUDE memory.x
INCLUDE defmt.x

PHDRS
{
  text PT_LOAD;
  data PT_LOAD;
  bss PT_LOAD;
}

# ISR_STACK_SIZE: `SCARS_ISR_STACK_SIZE` in the build environment,
# 4 KiB unset.
INCLUDE scars-isr-stack.x

# PLIC base address, and the absolute address of the hart-0 M-mode
# priority threshold register the trap handler saves and restores
# across context switches.
PROVIDE(_plic_base = 0x0C000000);
PROVIDE(_int_threshold_addr = 0x0C200000);

SECTIONS
{
  .text : {
    PROVIDE(_text_start = .);
    *(.text.init) *(.text .text.*)
    PROVIDE(_text_end = .);
    PROVIDE(main = abort);
  } >flash AT>flash :text

  # The GP register is set to point to _global_pointer. This is used for
  # GP-relative addressing of global symbols in .rodata, .data and
  # .bss-sections.
  PROVIDE(_global_pointer = .);

  .rodata : {
    PROVIDE(_rodata_start = .);
    *(.rodata .rodata.*)
    PROVIDE(_rodata_end = .);
  } >flash AT>flash :text

  .data : {
    . = ALIGN(4096);
    PROVIDE(_data_start = .);
    *(.sdata .sdata.*) *(.data .data.*)
    PROVIDE(_data_end = .);
  } >ram AT>ram :data

  # The ISR stack: its 32-byte PMP guard (`PMP_GUARD_SIZE` of
  # `scars-arch-riscv`) at its low end, aligned to the guard's size, and
  # ISR_STACK_SIZE bytes above the outermost trap's 16-byte frame.
  .bss :{
    . = ALIGN(32);
    PROVIDE(_isr_stack_start = .);
    . = . + 32 + ISR_STACK_SIZE + 16;
    . = ALIGN(16);
    PROVIDE(_isr_stack_end = .);

    PROVIDE(_bss_start = .);
    *(.tasks .tasks.*)
    *(.sbss .sbss.*) *(.bss .bss.*)
    PROVIDE(_bss_end = .);
    . = ALIGN(16);
  } >ram AT>ram :bss

  PROVIDE(_memory_start = ORIGIN(ram));
  PROVIDE(_memory_end = ORIGIN(ram) + LENGTH(ram));
}
