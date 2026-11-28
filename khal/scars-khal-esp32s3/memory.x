MEMORY
{
  # Internal SRAM 1 and 2 on the data bus, up to the ROM's data and
  # stack. Holds .data, which the second-stage bootloader loads, .bss and
  # the ISR stacks.
  dram (rw) : ORIGIN = 0x3FC88000, LENGTH = 0x3FCED710 - 0x3FC88000

  # Flash on the data cache bus, holding .rodata. The first mapped
  # segment starts a header in: `sizeof(esp_image_header_t) +
  # sizeof(esp_image_segment_header_t)` is 0x20, and the app descriptor
  # the bootloader looks for sits there.
  drom (r) : ORIGIN = 0x3C000020, LENGTH = 0x400000 - 0x20

  # Flash on the instruction cache bus, holding .text.
  irom (rx) : ORIGIN = 0x42000000, LENGTH = 0x400000

  # The upper half of internal SRAM 0, on the instruction bus alone, past
  # the 16 KiB the instruction cache takes from its lower half. Holds the
  # startup code, which runs ahead of the cache's configuration.
  iram (rx) : ORIGIN = 0x40374000, LENGTH = 0x4000
}
