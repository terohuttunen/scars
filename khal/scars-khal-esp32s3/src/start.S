# Entry point of core 0, which the second-stage bootloader calls with
# its own register windows live and its own vectors installed. It runs
# from SRAM: the bootloader maps the image's flash pages, but a fetch
# through the instruction cache returns no code until the cache's mode is
# configured, which this code does before its first call into flash.

.set PS_EXCM,   0x10
.set PS_UM,     0x20
.set PS_WOE,    0x40000
.set LOCK_LEVEL, 5

# Watchdog registers (TRM §13.4): the RTC watchdog and the super watchdog
# in RTC_CNTL, the main watchdog of each timer group.
.set RTC_CNTL_WDTCONFIG0,   0x60008098
.set RTC_CNTL_WDTWPROTECT,  0x600080B0
.set RTC_CNTL_SWD_CONF,     0x600080B4
.set RTC_CNTL_SWD_WPROTECT, 0x600080B8
.set TIMG0_WDTCONFIG0,      0x6001F048
.set TIMG0_WDTWPROTECT,     0x6001F064
.set TIMG1_WDTCONFIG0,      0x60020048
.set TIMG1_WDTWPROTECT,     0x60020064
# Write keys of the watchdogs' configuration registers.
.set WDT_WKEY,              0x50D83AA1
.set SWD_WKEY,              0x8F1D312A
# WDT_EN, and the flash boot mode enable of the RTC watchdog (bit 12)
# and of a timer group's (bit 14).
.set WDT_EN,                0x80000000
.set RWDT_FLASHBOOT_MOD_EN, 0x1000
.set MWDT_FLASHBOOT_MOD_EN, 0x4000
.set SWD_AUTO_FEED_EN,      0x80000000

# ROM functions that configure the caches (the ROM's `esp32s3.rom.ld`),
# each a windowed function taking its arguments in a2 to a4.
.set ROM_CONFIG_INSTRUCTION_CACHE_MODE, 0x40001a1c
.set ROM_CONFIG_DATA_CACHE_MODE,        0x40001a28
.set ROM_CACHE_SUSPEND_DCACHE,          0x400018b4
.set ROM_CACHE_RESUME_DCACHE,           0x400018c0
# The instruction cache: 16 KiB of internal SRAM 0's lower half, 8 ways,
# 32-byte lines. The data cache: 32 KiB of the top of internal SRAM 2,
# 8 ways, 32-byte lines.
.set ICACHE_SIZE,  0x4000
.set ICACHE_WAYS,  8
.set ICACHE_LINE,  32
.set DCACHE_SIZE,  0x8000
.set DCACHE_WAYS,  8
.set DCACHE_LINE,  32

# Clear `bits` in the watchdog configuration register `config`, which the
# write-protect register `protect` unlocks with `key`. Uses a2 to a4.
.macro WDT_CLEAR protect, config, key, bits
	movi	a2, \protect
	movi	a3, \key
	memw
	s32i	a3, a2, 0
	movi	a2, \config
	memw
	l32i	a3, a2, 0
	movi	a4, \bits
	or		a3, a3, a4
	xor		a3, a3, a4
	memw
	s32i	a3, a2, 0
	movi	a2, \protect
	movi	a3, 0
	memw
	s32i	a3, a2, 0
.endm

.section .iram0.text, "ax"
.global _start
.p2align 2
_start:
	# Mask every interrupt and window exception while the windows and
	# vectors are replaced.
	movi	a0, PS_EXCM | 15
	wsr		a0, ps
	rsync

	# Turn off every watchdog the bootloader leaves running, ahead of
	# anything that can fault or wait: a watchdog reset re-enumerates the
	# USB-Serial-JTAG, and the core is gone from the debugger. The super
	# watchdog, which resets the whole chip, is fed by hardware from here
	# on.
	WDT_CLEAR RTC_CNTL_WDTWPROTECT, RTC_CNTL_WDTCONFIG0, WDT_WKEY, (WDT_EN | RWDT_FLASHBOOT_MOD_EN)
	WDT_CLEAR TIMG0_WDTWPROTECT, TIMG0_WDTCONFIG0, WDT_WKEY, (WDT_EN | MWDT_FLASHBOOT_MOD_EN)
	WDT_CLEAR TIMG1_WDTWPROTECT, TIMG1_WDTCONFIG0, WDT_WKEY, (WDT_EN | MWDT_FLASHBOOT_MOD_EN)
	movi	a2, RTC_CNTL_SWD_WPROTECT
	movi	a3, SWD_WKEY
	memw
	s32i	a3, a2, 0
	movi	a2, RTC_CNTL_SWD_CONF
	memw
	l32i	a3, a2, 0
	movi	a4, SWD_AUTO_FEED_EN
	or		a3, a3, a4
	memw
	s32i	a3, a2, 0
	movi	a2, RTC_CNTL_SWD_WPROTECT
	movi	a3, 0
	memw
	s32i	a3, a2, 0

	movi	a0, 0
	wsr		a0, intenable
	# One live window, at window base 0: the bootloader's frames are
	# never returned to.
	movi	a0, 1
	wsr		a0, windowstart
	movi	a0, 0
	wsr		a0, windowbase
	rsync

	# Configure the caches through the ROM, on core 0's ISR stack with
	# windowed calls and every interrupt masked. The bootloader's vectors,
	# in SRAM, stay installed for the ROM's window exceptions: the
	# kernel's are in flash.
	movi	a0, 0
	movi	a1, _isr_stack_end
	movi	a2, PS_UM | PS_WOE | 15
	wsr		a2, ps
	rsync
	movi	a6, ICACHE_SIZE
	movi	a7, ICACHE_WAYS
	movi	a8, ICACHE_LINE
	movi	a2, ROM_CONFIG_INSTRUCTION_CACHE_MODE
	callx4	a2
	movi	a2, ROM_CACHE_SUSPEND_DCACHE
	callx4	a2
	movi	a6, DCACHE_SIZE
	movi	a7, DCACHE_WAYS
	movi	a8, DCACHE_LINE
	movi	a2, ROM_CONFIG_DATA_CACHE_MODE
	callx4	a2
	movi	a6, 0
	movi	a2, ROM_CACHE_RESUME_DCACHE
	callx4	a2
	movi	a2, PS_EXCM | 15
	wsr		a2, ps
	rsync

	# No thread runs until the first one starts: a trap saves into a
	# frame on the stack while THREADPTR is zero.
	movi	a0, 0
	wur		a0, threadptr
	movi	a2, _scars_vector_table
	wsr		a2, vecbase
	# The FPU, whose registers every trap frame saves.
	movi	a2, 1
	wsr		a2, cpenable
	rsync

	movi	a2, _bss_start
	movi	a3, _bss_end
	bgeu	a2, a3, 2f
1:
	s32i	a0, a2, 0
	addi	a2, a2, 4
	bltu	a2, a3, 1b
2:
	# The kernel's initialization runs on core 0's ISR stack, with
	# windowed calls and the kernel's interrupts masked at the local
	# lock's level, which the boot holds until the first thread.
	movi	a1, _isr_stack_end
	movi	a2, PS_UM | PS_WOE | LOCK_LEVEL
	wsr		a2, ps
	rsync
	# `init` is in flash, past `call4`'s reach from SRAM.
	movi	a2, init
	callx4	a2
3:
	j		3b

# Entry point of core 1, which the ROM's boot of the APP CPU jumps to
# once core 0's `launch_core1` has stored it and released the core. It
# runs from flash: core 0 has configured the instruction cache the cores
# share.
.section .text._start_core1, "ax"
.global _start_core1
.p2align 2
_start_core1:
	movi	a0, PS_EXCM | 15
	wsr		a0, ps
	rsync
	movi	a0, 0
	wsr		a0, intenable
	movi	a0, 1
	wsr		a0, windowstart
	movi	a0, 0
	wsr		a0, windowbase
	rsync

	movi	a0, 0
	wur		a0, threadptr
	movi	a2, _scars_vector_table
	wsr		a2, vecbase
	movi	a2, 1
	wsr		a2, cpenable
	rsync

	# The kernel's initialization of core 1 runs on its ISR stack, with
	# the kernel's interrupts masked at the local lock's level, which the
	# boot holds until the first thread.
	movi	a1, _core1_isr_stack_end
	movi	a2, PS_UM | PS_WOE | LOCK_LEVEL
	wsr		a2, ps
	rsync
	call4	init_core1
1:
	j		1b
