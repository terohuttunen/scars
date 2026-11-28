# Xtensa LX7 vectors, trap entry and exit, and the thread start.
#
# Every trap that reaches the kernel -- a level-1 interrupt or exception
# through the user exception vector, a level-2 or level-3 interrupt --
# enters `SAVE_FRAME`, which saves the interrupted context into a trap
# frame (`XtensaTrapFrame`) and spills every other register window to the
# stacks its frames own. The handler runs in a window of its own, which
# `WINDOWSTART` names alone, and the exit loads a frame back into the
# current window. A thread's state is its frame and its
# stack; the window it resumes in need not be the one it left.
#
# `THREADPTR` holds the frame of the thread the core runs, and 0 inside a
# trap and before the first thread: a trap taken from a thread saves into
# that thread's frame and runs on the core's ISR stack, and a trap taken
# from a trap (`THREADPTR` 0) saves into a frame on the interrupted stack.
# The outermost trap returns to the thread whose frame
# `CURRENT_THREAD_CONTEXT[core]` names, which the kernel may have changed.
#
# PS layout: INTLEVEL bits 0-3, EXCM bit 4, UM bit 5, OWB bits 8-11,
# CALLINC bits 16-17, WOE bit 18. Every context runs with UM set, so a
# level-1 interrupt or exception enters through the user exception vector.
# EXCM set masks the interrupts of levels 1 to 3 (EXCMLEVEL) and window
# exceptions; `SAVE_FRAME` and the trap exit run with it set.

.set PS_EXCM,   0x10
.set PS_UM,     0x20
.set PS_WOE,    0x40000

# Trap frame offsets, the layout of `XtensaTrapFrame`.
.set F_A0,        0
.set F_A1,        4
.set F_A2,        8
.set F_A3,        12
.set F_A4,        16
.set F_A5,        20
.set F_A6,        24
.set F_A7,        28
.set F_A8,        32
.set F_A9,        36
.set F_A10,       40
.set F_A11,       44
.set F_A12,       48
.set F_A13,       52
.set F_A14,       56
.set F_A15,       60
.set F_PC,        64
.set F_PS,        68
.set F_SAR,       72
.set F_LBEG,      76
.set F_LEND,      80
.set F_LCOUNT,    84
.set F_SCOMPARE1, 88
.set F_BR,        92
.set F_FCR,       96
.set F_FSR,       100
.set F_F0,        104
.set F_EXCCAUSE,  168
.set F_EXCVADDR,  172
.set FRAME_SIZE,  176

# EXCCAUSE of a MOVSP that finds its caller's registers spilled.
.set ALLOCA_CAUSE, 5

# Spill every live register window but the current one to its stack.
# Touching a12 after each rotation raises a window overflow for every
# live frame in the next three window units, oldest first, until the
# rotations reach the current window again. Requires PS.WOE set and
# PS.EXCM clear, and the current window's a1 as the interrupted code
# left it: the overflow of the frame that called the current one saves
# below that a1. 64 address registers are 16 window units: 3+3+3+3+4.
.macro SPILL_ALL_WINDOWS
	and		a12, a12, a12
	rotw	3
	and		a12, a12, a12
	rotw	3
	and		a12, a12, a12
	rotw	3
	and		a12, a12, a12
	rotw	3
	and		a12, a12, a12
	rotw	4
.endm

# Make the current window the only live one.
.macro ONLY_CURRENT_WINDOW tmp1, tmp2
	rsr		\tmp1, windowbase
	ssl		\tmp1
	movi	\tmp2, 1
	sll		\tmp2, \tmp2
	wsr		\tmp2, windowstart
	rsync
.endm

# a0 <- the index of the calling core: bit 13 of PRID.
.macro CORE_INDEX reg
	rsr		\reg, prid
	extui	\reg, \reg, 13, 1
.endm

# Save the context a level-`level` trap interrupted and leave the core
# ready for a windowed call:
#
#   a1 = the stack of the handler: the core's ISR stack top for a trap
#        from a thread, the frame itself for a trap from a trap,
#   a2 = the frame,
#   a3 = 1 for a trap from a thread, 0 for a trap from a trap,
#   WINDOWSTART = the current window, THREADPTR = 0,
#   PS = UM, WOE, INTLEVEL 3.
#
# Entered with PS.EXCM set and the interrupted a0 in EXCSAVE_level; the
# other address registers are the interrupted ones. a4 to a15 are read
# and left untouched up to the spill: they may hold registers of older
# frames, which the spill saves from them.
.macro SAVE_FRAME level
	rur		a0, threadptr
	bnez	a0, 1f
	# A trap from a trap: the frame sits below the interrupted code's
	# base save area, the 16 bytes under its a1 where the overflow of its
	# caller saves that caller's a0 to a3.
	movi	a0, -(FRAME_SIZE + 16)
	add		a0, a1, a0
1:
	s32i	a1, a0, F_A1
	s32i	a2, a0, F_A2
	s32i	a3, a0, F_A3
	s32i	a4, a0, F_A4
	s32i	a5, a0, F_A5
	s32i	a6, a0, F_A6
	s32i	a7, a0, F_A7
	s32i	a8, a0, F_A8
	s32i	a9, a0, F_A9
	s32i	a10, a0, F_A10
	s32i	a11, a0, F_A11
	s32i	a12, a0, F_A12
	s32i	a13, a0, F_A13
	s32i	a14, a0, F_A14
	s32i	a15, a0, F_A15
	rsr		a2, excsave\level
	s32i	a2, a0, F_A0
	rsr		a2, epc\level
	s32i	a2, a0, F_PC
.if \level == 1
	# The exception set EXCM in PS; the interrupted code ran with it
	# clear.
	rsr		a2, ps
	movi	a3, ~PS_EXCM
	and		a2, a2, a3
	s32i	a2, a0, F_PS
	rsr		a2, exccause
	s32i	a2, a0, F_EXCCAUSE
	rsr		a2, excvaddr
	s32i	a2, a0, F_EXCVADDR
.else
	rsr		a2, eps\level
	s32i	a2, a0, F_PS
	movi	a2, 0
	s32i	a2, a0, F_EXCCAUSE
	s32i	a2, a0, F_EXCVADDR
.endif
	rsr		a2, sar
	s32i	a2, a0, F_SAR
	rsr		a2, lbeg
	s32i	a2, a0, F_LBEG
	rsr		a2, lend
	s32i	a2, a0, F_LEND
	rsr		a2, lcount
	s32i	a2, a0, F_LCOUNT
	rsr		a2, scompare1
	s32i	a2, a0, F_SCOMPARE1
	rsr		a2, br
	s32i	a2, a0, F_BR
	rur		a2, fcr
	s32i	a2, a0, F_FCR
	rur		a2, fsr
	s32i	a2, a0, F_FSR
	ssi		f0, a0, F_F0 + 0
	ssi		f1, a0, F_F0 + 4
	ssi		f2, a0, F_F0 + 8
	ssi		f3, a0, F_F0 + 12
	ssi		f4, a0, F_F0 + 16
	ssi		f5, a0, F_F0 + 20
	ssi		f6, a0, F_F0 + 24
	ssi		f7, a0, F_F0 + 28
	ssi		f8, a0, F_F0 + 32
	ssi		f9, a0, F_F0 + 36
	ssi		f10, a0, F_F0 + 40
	ssi		f11, a0, F_F0 + 44
	ssi		f12, a0, F_F0 + 48
	ssi		f13, a0, F_F0 + 52
	ssi		f14, a0, F_F0 + 56
	ssi		f15, a0, F_F0 + 60

	# a3: whether the trap interrupted a thread.
	rur		a3, threadptr
	movi	a2, 0
	wur		a2, threadptr

	# The spill takes window overflow exceptions, which need EXCM clear;
	# INTLEVEL 3 holds off the kernel's interrupts meanwhile.
	movi	a2, PS_UM | PS_WOE | 3
	wsr		a2, ps
	rsync
	SPILL_ALL_WINDOWS
	ONLY_CURRENT_WINDOW a2, a1

	beqz	a3, 2f
	CORE_INDEX a2
	bnez	a2, 3f
	movi	a1, _isr_stack_end
	j		4f
3:
	movi	a1, _core1_isr_stack_end
	j		4f
2:
	mov		a1, a0
4:
	mov		a2, a0
.endm

# Raise PS to INTLEVEL `level` with EXCM clear, and call
# `kernel_trap_handler(frame, level, exccause, outermost)`; returns to the
# trap exit. Follows `SAVE_FRAME`.
.macro CALL_TRAP_HANDLER level
	movi	a0, PS_UM | PS_WOE | \level
	wsr		a0, ps
	rsync
	# No return address: the handler's stack ends here.
	movi	a0, 0
	mov		a6, a2
	movi	a7, \level
	l32i	a8, a2, F_EXCCAUSE
	mov		a9, a3
	# The handler may sit past `call4`'s reach.
	movi	a11, kernel_trap_handler
	callx4	a11
	j		_scars_trap_exit
.endm

# ------------------------------------------------------------------------
# Vector table, at VECBASE. Each vector saves a0 in its level's EXCSAVE
# and jumps to its handler. `.scars_vectors` and `.scars_trap`, the code
# every trap and window exception runs, are placed by the platform's
# linker script, with `.scars_trap`'s literals ahead of it and within
# `j`'s reach of the vectors.

.section .scars_vectors, "ax"
.global _scars_vector_table
.p2align 10
_scars_vector_table:

.org 0x000
_WindowOverflow4:
	s32e	a0, a5, -16
	s32e	a1, a5, -12
	s32e	a2, a5, -8
	s32e	a3, a5, -4
	rfwo

.org 0x040
_WindowUnderflow4:
	l32e	a0, a5, -16
	l32e	a1, a5, -12
	l32e	a2, a5, -8
	l32e	a3, a5, -4
	rfwu

.org 0x080
_WindowOverflow8:
	s32e	a0, a9, -16
	l32e	a0, a1, -12
	s32e	a2, a9, -8
	s32e	a1, a9, -12
	s32e	a3, a9, -4
	s32e	a4, a0, -32
	s32e	a5, a0, -28
	s32e	a6, a0, -24
	s32e	a7, a0, -20
	rfwo

.org 0x0C0
_WindowUnderflow8:
	l32e	a1, a9, -12
	l32e	a0, a9, -16
	l32e	a7, a1, -12
	l32e	a2, a9, -8
	l32e	a4, a7, -32
	l32e	a3, a9, -4
	l32e	a5, a7, -28
	l32e	a6, a7, -24
	l32e	a7, a7, -20
	rfwu

.org 0x100
_WindowOverflow12:
	s32e	a0, a13, -16
	l32e	a0, a1, -12
	s32e	a1, a13, -12
	s32e	a2, a13, -8
	s32e	a3, a13, -4
	s32e	a4, a0, -48
	s32e	a5, a0, -44
	s32e	a6, a0, -40
	s32e	a7, a0, -36
	s32e	a8, a0, -32
	s32e	a9, a0, -28
	s32e	a10, a0, -24
	s32e	a11, a0, -20
	rfwo

.org 0x140
_WindowUnderflow12:
	l32e	a1, a13, -12
	l32e	a0, a13, -16
	l32e	a11, a1, -12
	l32e	a2, a13, -8
	l32e	a4, a11, -48
	l32e	a8, a11, -32
	l32e	a3, a13, -4
	l32e	a5, a11, -44
	l32e	a6, a11, -40
	l32e	a7, a11, -36
	l32e	a9, a11, -28
	l32e	a10, a11, -24
	l32e	a11, a11, -20
	rfwu

.org 0x180
_Level2InterruptVector:
	wsr		a0, excsave2
	j		_scars_level2

.org 0x1C0
_Level3InterruptVector:
	wsr		a0, excsave3
	j		_scars_level3

# Levels 4 and 5 have no line the khal routes a source to; level 6 is
# the debug exception, level 7 the NMI, which no source reaches. The
# kernel exception vector serves code with PS.UM clear, which no
# context runs. A double exception is an exception taken with PS.EXCM
# set: a fault in the code of a vector. Each parks the core where a
# debugger finds it.
.org 0x200
_Level4InterruptVector:
	j		_Level4InterruptVector

.org 0x240
_Level5InterruptVector:
	j		_Level5InterruptVector

.org 0x280
_DebugExceptionVector:
	j		_DebugExceptionVector

.org 0x2C0
_NMIExceptionVector:
	j		_NMIExceptionVector

.org 0x300
_KernelExceptionVector:
	j		_KernelExceptionVector

.org 0x340
_UserExceptionVector:
	wsr		a0, excsave1
	j		_scars_user_exception

.org 0x3C0
_DoubleExceptionVector:
	j		_DoubleExceptionVector

# ------------------------------------------------------------------------
# Handlers.

.section .scars_trap, "ax"
.p2align 2

# Level-1 interrupts and every exception but the window exceptions.
_scars_user_exception:
	rsr		a0, exccause
	bnei	a0, ALLOCA_CAUSE, _scars_level1

# MOVSP found its caller's a0 to a3 spilled: reload them through the
# underflow handler of the caller's window size, which returns to the
# MOVSP. PS.OWB is moved to the window the handler runs in, the one
# `rotw -1` selects. The caller's window size is in the top two bits of
# the faulting frame's a0, which EXCSAVE1 holds.
	rsr		a0, windowbase
	rotw	-1
	rsr		a2, ps
	extui	a3, a2, 8, 4
	xor		a3, a3, a4
	rsr		a4, excsave1
	slli	a3, a3, 8
	xor		a2, a2, a3
	wsr		a2, ps
	rsync
	bbsi	a4, 31, 1f
	j		_WindowUnderflow4
1:
	rotw	-1
	bbsi	a8, 30, 2f
	j		_WindowUnderflow8
2:
	rotw	-1
	j		_WindowUnderflow12

_scars_level1:
	SAVE_FRAME 1
	CALL_TRAP_HANDLER 1

_scars_level2:
	SAVE_FRAME 2
	CALL_TRAP_HANDLER 2

_scars_level3:
	SAVE_FRAME 3
	CALL_TRAP_HANDLER 3

# The exit of every trap. a2 is the frame `SAVE_FRAME` saved and a3
# whether it interrupted a thread, which the handler's call4 preserved.
# A trap from a thread resumes the thread `CURRENT_THREAD_CONTEXT[core]`
# names and makes its frame the core's `THREADPTR`; a trap from a trap
# resumes the frame it saved.
_scars_trap_exit:
	movi	a0, PS_UM | PS_EXCM | 3
	wsr		a0, ps
	rsync
	beqz	a3, _scars_restore_frame
	CORE_INDEX a0
	movi	a2, CURRENT_THREAD_CONTEXT
	addx4	a2, a0, a2
	l32i	a2, a2, 0
	wur		a2, threadptr

# Load the frame at a2 into the current window and return to its pc with
# its PS. Entered with PS.EXCM set; `rfe` clears it.
.global _scars_restore_frame
_scars_restore_frame:
	ONLY_CURRENT_WINDOW a0, a3
	l32i	a0, a2, F_SAR
	wsr		a0, sar
	l32i	a0, a2, F_LBEG
	wsr		a0, lbeg
	l32i	a0, a2, F_LEND
	wsr		a0, lend
	l32i	a0, a2, F_LCOUNT
	wsr		a0, lcount
	l32i	a0, a2, F_SCOMPARE1
	wsr		a0, scompare1
	l32i	a0, a2, F_BR
	wsr		a0, br
	l32i	a0, a2, F_FCR
	wur		a0, fcr
	l32i	a0, a2, F_FSR
	wur		a0, fsr
	lsi		f0, a2, F_F0 + 0
	lsi		f1, a2, F_F0 + 4
	lsi		f2, a2, F_F0 + 8
	lsi		f3, a2, F_F0 + 12
	lsi		f4, a2, F_F0 + 16
	lsi		f5, a2, F_F0 + 20
	lsi		f6, a2, F_F0 + 24
	lsi		f7, a2, F_F0 + 28
	lsi		f8, a2, F_F0 + 32
	lsi		f9, a2, F_F0 + 36
	lsi		f10, a2, F_F0 + 40
	lsi		f11, a2, F_F0 + 44
	lsi		f12, a2, F_F0 + 48
	lsi		f13, a2, F_F0 + 52
	lsi		f14, a2, F_F0 + 56
	lsi		f15, a2, F_F0 + 60
	l32i	a0, a2, F_PC
	wsr		a0, epc1
	# EXCM stays set until `rfe`, which masks the kernel's interrupts
	# whatever INTLEVEL the frame resumes at.
	l32i	a0, a2, F_PS
	movi	a3, PS_EXCM
	or		a0, a0, a3
	wsr		a0, ps
	rsync
	isync
	l32i	a3, a2, F_A3
	l32i	a4, a2, F_A4
	l32i	a5, a2, F_A5
	l32i	a6, a2, F_A6
	l32i	a7, a2, F_A7
	l32i	a8, a2, F_A8
	l32i	a9, a2, F_A9
	l32i	a10, a2, F_A10
	l32i	a11, a2, F_A11
	l32i	a12, a2, F_A12
	l32i	a13, a2, F_A13
	l32i	a14, a2, F_A14
	l32i	a15, a2, F_A15
	l32i	a1, a2, F_A1
	l32i	a0, a2, F_A0
	l32i	a2, a2, F_A2
	rfe

.section .text.scars_thread, "ax"
.p2align 2

# `_scars_start_first_thread(frame)`: run the thread whose frame is
# `frame`, the core's idle thread, from that frame. The caller's windows
# are dropped: the core never returns to them.
.global _scars_start_first_thread
_scars_start_first_thread:
	entry	a1, 16
	movi	a3, PS_UM | PS_EXCM | 3
	wsr		a3, ps
	rsync
	wur		a2, threadptr
	# `_scars_restore_frame` may sit past `j`'s reach.
	movi	a0, _scars_restore_frame
	jx		a0

# Entry of every thread, from the frame `ContextInfo::init` writes: a2 is
# the thread's main function, a3 its argument, a1 its stack top and a0
# zero. call4 leaves this frame's window to the overflow alone, which
# reads no caller's stack pointer.
.global _scars_thread_start
_scars_thread_start:
	mov		a6, a3
	callx4	a2
	call4	_scars_thread_returned
1:
	j		1b
