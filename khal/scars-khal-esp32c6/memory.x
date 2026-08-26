MEMORY
{
  # HP SRAM, holding .data and .bss. The ROM bootloader loads these
  # segments out of the image before jumping to the entry point.
  ram (wxa!r) : ORIGIN = 0x40800000, LENGTH = 0x6E610

  # Flash, mapped for execute-in-place. The first mapped segment starts
  # a header in: `sizeof(esp_image_header_t) + sizeof(esp_image_segment_header_t)`
  # is 0x20, and the app descriptor the bootloader looks for sits there.
  rom (rx) : ORIGIN = 0x42000020, LENGTH = 0x3FFFE0
}
