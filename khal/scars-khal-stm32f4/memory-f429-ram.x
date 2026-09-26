/* STM32F429 layout of an image a debugger loads into SRAM, selected by
 * `SCARS_MEMORY=ram`. SRAM1-3 are contiguous from 0x20000000 (192 KiB):
 * FLASH, the code and its read-only data, takes the bottom 168 KiB, and
 * RAM, the data, bss and ISR stack, the top 24 KiB. An image past either
 * region fails to link. */
MEMORY
{
  FLASH (rwx) : ORIGIN = 0x20000000, LENGTH = 168K
  RAM (rwx)   : ORIGIN = 0x2002A000, LENGTH = 24K
}
