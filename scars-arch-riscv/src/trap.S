.option norvc
.altmacro

.section .text
.global _start_first_thread, _trap_vector
.align 4
_start_first_thread:
	# First thread context is the first and only parameter in a0
	mv		a5, a0

	# Store first thread context pointer to CURRENT_THREAD_CONTEXT
	la 		a1, CURRENT_THREAD_CONTEXT
	sw		a0, 0(a1)

	mv 		t6, a0

	csrw	mscratch, t6

	# Move the thread's PMP guard, entry 1, to the thread's stack.
.if {stack_guard}
	lw		t0, {stack_guard_offset}(t6)
	csrw	pmpaddr1, t0
.endif

	# set mepc to context pc
	lw		t0, (29 * 4)(t6)
	csrw	mepc, t0

	# Restore mpie and mpp bits of mstatus register from context.
	lw 	    t0, (30 * 4)(t6)
	li      t1, 0x1880  # mask for mpie (7) and mpp (11,12) bits
	and     t0, t0, t1
	csrrc   x0, mstatus, t1
	csrrs   x0, mstatus, t0

	j		restore_callee
_trap_vector:
	# The current thread context is stored in the mscratch register.
	# When trap interrupts a thread, the mscratch is pointing to the
	# context-variable in its TCB. In nested interrupts mscratch
	# is NULL.

	# Swap mscratch and t6; this copies the machine context address
	# from mscratch to t6, while saving the original value of t6 to
	# mscratch.
	csrrw	t6, mscratch, t6

	# If t6 i.e. mscratch is NULL, there is no current thread, or we
	# are in nested interrupt handler. If context address is
	# non-null, then jump directly to saving the current context
	# to the address.
	bnez	t6, save_context_to_thread

	# If context address was null, then we are in nested trap, and
	# current context is saved into ISR stack.
save_context_to_stack:
.if {stack_guard}
	# The 80-byte frame fits above the ISR stack's PMP guard with `sp`
	# at least 80 bytes above the guard's top. Below that, the ISR stack
	# has overflowed, and the trap saves nothing: every load or store
	# into the guard addresses `sp` or above, so a fault of the guard
	# has `sp` below the guard's top. t6 is free: the interrupted t6 is
	# in mscratch.
	la		t6, _isr_stack_start + {isr_guard_size} + 20*4
	bgeu	sp, t6, 1f
	csrr	t6, mcause
	bltz	t6, 2f
	addi	t6, t6, -8
	beqz	t6, 2f
	addi	t6, t6, -1
	beqz	t6, 2f
	addi	t6, t6, -2
	beqz	t6, 2f
	# An exception other than an environment call (`mcause` 8, 9 and
	# 11) is a fault, which the kernel does not return from. It runs
	# from the top of the ISR stack, the interrupted handlers' frames
	# discarded.
	la		sp, _isr_stack_end
	addi	sp, sp, -16
	# kernel_trap_handler's `outermost`: 0, as for any nested trap.
	li		a3, 0
	j		enter_handler
2:
	# An interrupt or an environment call takes a store access fault at
	# the guard's low end: `pmp_guard::enable` arms the guard ahead of
	# the first thread, whose start unmasks interrupts. The null
	# mscratch makes the fault's trap a nested one, which `sp` takes to
	# the fault path.
	csrw	mscratch, x0
	la		t6, _isr_stack_start
	sw		zero, 0(t6)
1:
.endif
	# Frame of 20 words (80 bytes, keeps 16-byte stack alignment):
	# marker, 16 caller-saved GPRs, mepc, mstatus, one pad word.
	addi 	sp, sp, -(20*4)

	sw		x1,  (1*4)(sp)
	sw		x5,  (2*4)(sp)
	sw		x6,  (3*4)(sp)
	sw		x7,  (4*4)(sp)
	sw		x10, (5*4)(sp)
	sw		x11, (6*4)(sp)
	sw		x12, (7*4)(sp)
	sw		x13, (8*4)(sp)
	sw		x14, (9*4)(sp)
	sw		x15, (10*4)(sp)
	sw		x16, (11*4)(sp)
	sw		x17, (12*4)(sp)
	sw		x28, (13*4)(sp)
	sw		x29, (14*4)(sp)
	sw		x30, (15*4)(sp)

	# original value of t6 is in mscratch
	csrr	t6, mscratch
	sw 		x31, (16*4)(sp)

	# Save mepc and mstatus: the handler call below clobbers them,
	# and the interrupted outer handler must be resumed with mret.
	csrr	t6, mepc
	sw		t6, (17*4)(sp)
	csrr	t6, mstatus
	sw		t6, (18*4)(sp)

	# Push marker 1 to denote that context is saved to stack
	li      t6, 1
	sw      t6, (0*4)(sp)

	# kernel_trap_handler's `outermost`: 0, the trap returns to a
	# handler. a3 is saved above.
	li		a3, 0

	j 		enter_handler

save_context_to_thread:
	# Save caller context to thread. No need to save x0, as it is
	# hardwired to zero. Callee context is saved in context switch.
	# Also save x2 (aka. sp), because it is replaced by ISR stack pointer.
	sw		x1, (0*4)(t6)
	sw      x2, (1*4)(t6)
	sw		x5, (2*4)(t6)
	sw		x6, (3*4)(t6)
	sw		x7, (4*4)(t6)
	sw		x10, (7*4)(t6)
	sw		x11, (8*4)(t6)
	sw		x12, (9*4)(t6)
	sw		x13, (10*4)(t6)
	sw		x14, (11*4)(t6)
	sw		x15, (12*4)(t6)
	sw		x16, (13*4)(t6)
	sw		x17, (14*4)(t6)
	sw		x28, (25*4)(t6)
	sw		x29, (26*4)(t6)
	sw		x30, (27*4)(t6)

	# The interrupted thread's t6 (aka. x31) is in mscratch.
	csrr	t5, mscratch
	sw      t5, (28*4)(t6)

	# store mepc CSR to thread context
	csrr	t5, mepc
	sw		t5, (29*4)(t6)

	# store mstatus CSR to thread context
	csrr 	t5, mstatus
	sw 		t5, (30*4)(t6)

	# Save the interrupt priority threshold into the thread context.
	# The threshold register's absolute address comes from the platform
	# linker script: its offset is not the same on every controller.
	la		t5, _int_threshold_addr
	lw		t5, 0(t5)
	sw		t5, (31*4)(t6)

	# Set stack pointer to ISR stack
	# The 16-byte frame keeps the
	# psABI stack alignment for the handler call.
	la	    sp, _isr_stack_end
	addi    sp, sp, -16

	# Push current thread context to ISR stack. This is later used
	# to determine if context switch is required.
	sw		t6, (1*4)(sp)

	# Push marker 0 to ISR stack to denote that when returning, context
	# should be restored from thread.
	sw      x0, (0*4)(sp)

	# kernel_trap_handler's `outermost`: 1, the trap returns to a
	# thread. a3 is saved in the thread context above.
	li		a3, 1

enter_handler:
	# Set context address in mscratch to null to denote that we are in a
	# trap handler. Nested trap will be detected from null mscratch.
	csrw	mscratch, x0

	# Load kernel_trap_handler parameters to registers a0..a2; a3 is
	# `outermost`, set by the save path above.
	# Machine Exception Program Counter.

	csrr	a0, mepc
	# Machine trap value. Maybe zero, or contain some trap-specific
	# information such as faulting virtual address.
	csrr	a1, mtval
	# Machine Cause Register. Contains a code indicating the event that
	# caused the trap.
	csrr	a2, mcause

	jal    	kernel_trap_handler

_enter_user:
	# Get marker from ISR stack:
	#  0 = restore from thread context
	#  1 = restore from ISR stack
	lw      t5, 0(sp)
	addi    sp, sp, 4
	beqz    t5, return_to_thread

return_to_interrupt:
	# Nested trap: restore mepc and mstatus first (mstatus.MIE is 0
	# both in the saved value and now, so this cannot re-enable
	# interrupts before mret), then the caller-saved GPRs.
	lw		t6, (16*4)(sp)
	csrw	mepc, t6
	lw		t6, (17*4)(sp)
	csrw	mstatus, t6

	lw		x1,  (0*4)(sp)
	lw		x5,  (1*4)(sp)
	lw		x6,  (2*4)(sp)
	lw		x7,  (3*4)(sp)
	lw		x10, (4*4)(sp)
	lw		x11, (5*4)(sp)
	lw		x12, (6*4)(sp)
	lw		x13, (7*4)(sp)
	lw		x14, (8*4)(sp)
	lw		x15, (9*4)(sp)
	lw		x16, (10*4)(sp)
	lw		x17, (11*4)(sp)
	lw		x28, (12*4)(sp)
	lw		x29, (13*4)(sp)
	lw		x30, (14*4)(sp)
	lw		x31, (15*4)(sp)  # x31 == t6

	addi	sp, sp, (19*4)

	# Resume the interrupted outer handler at the trapped
	# instruction; mret restores MIE from MPIE.
	mret
return_to_thread:
	# Pop current thread context before calling trap handler from the stack to t5
	lw 		t5, 0(sp)
	addi 	sp, sp, 4

	# Read current thread context after trap handler to t6 (aka. x31)
	la      t0, CURRENT_THREAD_CONTEXT
	lw      t6, 0(t0)

	# Restore the PLIC priority threshold from the incoming thread
	# context (t6). t0/t1 are scratch; t5 (pre-handler context) and t6
	# (incoming context) hold the switch operands used below.
	lw		t0, (31*4)(t6)
	la		t1, _int_threshold_addr
	sw		t0, 0(t1)

	# Returning to thread from the outermost interrupt, set mscratch
	# to current context.
	csrw	mscratch, t6

	# Move the thread's PMP guard, entry 1, to the incoming thread's
	# stack. The `mret` into the thread leaves `MPP` at user mode under
	# `mstatus.MPRV`, which checks its loads and stores against the guard.
.if {stack_guard}
	lw		t0, {stack_guard_offset}(t6)
	csrw	pmpaddr1, t0
.endif

	# set mepc to context pc
	lw		t0, (29 * 4)(t6)
	csrw	mepc, t0

	# Restore mpie and mpp bits of mstatus register from context.
	lw 	    t0, (30 * 4)(t6)
	li      t1, 0x1880  # mask for mpie (7) and mpp (11,12) bits
	and     t0, t0, t1
	csrrc   x0, mstatus, t1
	csrrs   x0, mstatus, t0

	# If pre- and post- trap handler contexts are the same then there is no need
	# for context switch. Need only to restore caller saved registers.
	beq		t5, t6, restore_caller

	# Context switch required, store callee registers to thread context before
	# restoring callee registers from the next thread. Caller preserved registers
	# were already stored in the trap entry. Do not save sp, which was also
	# saved in trap entry.
	sw      x8, (5*4)(t5)
	sw      x9, (6*4)(t5)
	sw      x18, (15*4)(t5)
	sw      x19, (16*4)(t5)
	sw      x20, (17*4)(t5)
	sw      x21, (18*4)(t5)
	sw      x22, (19*4)(t5)
	sw      x23, (20*4)(t5)
	sw      x24, (21*4)(t5)
	sw      x25, (22*4)(t5)
	sw      x26, (23*4)(t5)
	sw      x27, (24*4)(t5)

restore_callee:
	# Callee-Saved Registers:
	# x8, x9, x18 to x27, but not x2 (see below).
	lw      x8, (5*4)(t6)
	lw      x9, (6*4)(t6)
	lw      x18, (15*4)(t6)
	lw      x19, (16*4)(t6)
	lw      x20, (17*4)(t6)
	lw      x21, (18*4)(t6)
	lw      x22, (19*4)(t6)
	lw      x23, (20*4)(t6)
	lw      x24, (21*4)(t6)
	lw      x25, (22*4)(t6)
	lw      x26, (23*4)(t6)
	lw      x27, (24*4)(t6)

restore_caller:
	# Restore sp as it was clobbered by the ISR stack pointer
	lw		x2, (1*4)(t6)

	# Caller-Saved Registers:
	# All registers from x0 to x31 (except those listed as callee-saved)
	lw		x1, (0*4)(t6)
	lw		x5, (2*4)(t6)
	lw		x6, (3*4)(t6)
	lw		x7, (4*4)(t6)
	lw		x10, (7*4)(t6)
	lw		x11, (8*4)(t6)
	lw		x12, (9*4)(t6)
	lw		x13, (10*4)(t6)
	lw		x14, (11*4)(t6)
	lw		x15, (12*4)(t6)
	lw		x16, (13*4)(t6)
	lw		x17, (14*4)(t6)
	lw		x28, (25*4)(t6)
	lw		x29, (26*4)(t6)
	lw		x30, (27*4)(t6)
	lw		x31, (28*4)(t6)  # x31 == t6

	mret
