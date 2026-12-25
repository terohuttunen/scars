INCLUDE scars.x
/* The main stack's low end, the base of its 256-byte MPU guard, ahead
 * of cortex-m-rt's `PROVIDE` of `_stack_end`. */
INCLUDE scars-isr-stack.x
INCLUDE link.x
/* The checks of the main stack's low end, behind `memory.x`. */
INCLUDE scars-isr-stack-check.x
INCLUDE defmt.x
