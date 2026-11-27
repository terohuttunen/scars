/* nRF52840 layout of an image a debugger loads into RAM, selected by
 * `SCARS_MEMORY=ram`. RAM is 256 KiB from 0x20000000: FLASH, the code
 * and its read-only data, takes the bottom 192 KiB, and RAM, the data,
 * bss and ISR stack, the top 64 KiB. An image past either region fails
 * to link. */
MEMORY
{
  FLASH (rwx) : ORIGIN = 0x20000000, LENGTH = 192K
  RAM (rwx)   : ORIGIN = 0x20030000, LENGTH = 64K
}
