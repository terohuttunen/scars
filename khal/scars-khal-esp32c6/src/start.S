# Copyright (C) 2020 Ultic Oy

# Disable compressed instructions
.option norvc

.section .text.init
.global _start
_start:
	# Make sure supervisor address translation and protection is disabled
	# during the bootstrap for each hart until we are ready to turn MMU on.
	# TBD: this does not work without MMU
	# csrw	satp, zero

	# Park hart if not hart0.
	csrr	t0, mhartid
	bnez	t0, park


	# Set trap-handler vector. `mtvec` on this core keeps only a
	# 256-byte-aligned base and forces vectored mode, so it is pointed at
	# the aligned entry table rather than at the handler directly.
	la	t2, _trap_vector_table
	csrw	mtvec, t2

	# No thread runs until the first one starts: the trap handler saves
	# a trap on the stack while mscratch is zero, and a service call
	# stays requested. The boot ROM and bootloader leave it undefined.
	csrw	mscratch, zero

	# Initialize .bss-section to zero with 32bit stores
	# TODO: on 64bit architecture, use 64bit stores
	la	a0, _bss_start
	la	a1, _bss_end
	bgeu    a0, a1, skip_bss_init
bss_init:
	sw	zero, 0(a0)
	addi	a0, a0, 4
	bltu	a0, a1, bss_init
skip_bss_init:

	# Initialize stack pointer to end of isr stack area
	la	sp, _isr_stack_end


.option push
	# Set RISCV specific assembler options for `la` instruction
	# generation. Initial load of GP must be done unrelaxed, or
	# the linker will try to generate relaxed GP-relative loads.
	# Without relaxation the linker generates a non-relative load.
.option norelax
	la		gp, _global_pointer
.option pop
	# Make a non-returnable far-jump to kernel main written in Rust
	tail	init

	# Harts that do not bootstrap are parked here waiting for
	# an interrupt.
park:	wfi
	j	park

	# Trap entry table. This core's `mtvec` is WARL: it keeps only a
	# 256-byte-aligned base and forces vectored mode, so it cannot point
	# straight at `_trap_vector`. In vectored mode an interrupt of cause
	# N enters at offset 4*N and an exception at offset 0; every entry
	# lands on `_trap_vector`, which reads `mcause` and dispatches.
.section .text.trap_vector_table
.global _trap_vector_table
.p2align 8
_trap_vector_table:
.rept 32
	j	_trap_vector
.endr
