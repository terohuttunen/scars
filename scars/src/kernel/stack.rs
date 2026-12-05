//! Thread stacks. [`Stack::init`] splits a [`Stack<SIZE>`] static into a
//! reserved span at its low end and the stack proper, aligned to the
//! khal's `StackAlignment`, which grows down from
//! [`StackRefMut::bottom_ptr`]. The khal's `STACK_GUARD_SIZE` selects the
//! reserved span: the khal's stack guard under `Some(n)`, empty under a
//! stack limit, `Some(0)`, and the canary under `None`. `init` paints the
//! canary and the stack proper with `PAINT_BYTE`.
//!
//! The kernel accesses no byte of a guard, and no reference covers one
//! once `init` returns. The canary holds the paint until an overflow
//! writes it, which [`StackRefMut::is_alive`] checks. The painted words
//! left at the low end of the stack proper bound the deepest use of the
//! stack, which [`StackRefMut::peak_used`] measures.

use crate::kernel::hal::{MIN_STACK_SIZE, STACK_GUARD_SIZE, StackAlignment};
use aligned::Aligned;
use static_cell::ConstStaticCell;

/// The unit the stack proper is sized in: the alignment of the khal's
/// `StackAlignment`.
const ELEMENT_SIZE: usize = core::mem::align_of::<StackAlignment>();

/// Bytes of the khal's stack guard; none under a stack limit and on a
/// stack the khal does not check.
const GUARD_SIZE: usize = match STACK_GUARD_SIZE {
    Some(size) => size,
    None => 0,
};

/// Bytes of the canary: none on a stack the khal checks, otherwise 16 or
/// one stack element where that is larger.
const CANARY_SIZE: usize = if STACK_GUARD_SIZE.is_some() {
    0
} else if ELEMENT_SIZE > 16 {
    ELEMENT_SIZE
} else {
    16
};

/// Bytes below the stack proper: the khal's stack guard and the canary,
/// one of them empty.
const RESERVED_SIZE: usize = GUARD_SIZE + CANARY_SIZE;

/// The byte `init` paints the canary and the stack proper with.
const PAINT_BYTE: u8 = 0xA5;
/// A word of `PAINT_BYTE`s, the unit `peak_used` scans in.
const PAINT_WORD: u32 = u32::from_ne_bytes([PAINT_BYTE; 4]);
const WORD_SIZE: usize = core::mem::size_of::<u32>();

/// A stack element holds whole paint words.
const _: () = assert!(ELEMENT_SIZE % WORD_SIZE == 0);

/// A guard is whole stack elements, so the stack proper above it starts
/// aligned.
const _: () = assert!(
    GUARD_SIZE % ELEMENT_SIZE == 0,
    "the khal's STACK_GUARD_SIZE must be a multiple of its StackAlignment"
);

pub struct Stack<const SIZE: usize>(ConstStaticCell<Aligned<StackAlignment, [u8; SIZE]>>);

impl<const SIZE: usize> Stack<SIZE> {
    /// `SIZE` holds the reserved span and, in whole stack elements behind
    /// it, the khal's `MIN_STACK_SIZE`; `new` evaluates it.
    const SIZE_HOLDS_MINIMUM: () = assert!(
        SIZE >= RESERVED_SIZE
            && (SIZE - RESERVED_SIZE) / ELEMENT_SIZE * ELEMENT_SIZE >= MIN_STACK_SIZE,
        "Stack SIZE must hold the reserved span and the khal's MIN_STACK_SIZE"
    );

    /// A stack of `SIZE` bytes. `SIZE` holds the reserved span that
    /// `init` splits off the front of the allocation: the khal's stack
    /// guard, nothing under a stack limit, or on a stack the khal does
    /// not check a canary of 16 bytes or one stack element where that is
    /// larger. Behind it `SIZE` holds the khal's `MIN_STACK_SIZE` in whole
    /// stack elements; a smaller `SIZE` fails to compile.
    pub const fn new() -> Stack<SIZE> {
        let () = Self::SIZE_HOLDS_MINIMUM;
        Stack(ConstStaticCell::new(Aligned([0; SIZE])))
    }

    /// Split the stack into the reserved span and the stack proper, and
    /// paint the canary and the stack proper. Panics on a second call.
    pub fn init(&'static self) -> StackRefMut {
        StackRefMut::paint(&mut self.0.take()[..])
    }
}

/// `Stack::new` rejects a `SIZE` below the reserved span.
///
/// ```compile_fail,E0080
/// #![no_std]
///
/// static STACK: scars::Stack<8> = scars::Stack::new();
/// # fn main() {}
/// ```
#[cfg(doctest)]
struct NewRejectsSmallSize;

/// StackRef provides size-erased view to statically allocated Stack<SIZE>
pub struct StackRefMut {
    /// The canary and above it the stack proper, whole stack elements
    /// aligned to `StackAlignment`.
    memory: &'static mut [u8],
}

impl StackRefMut {
    /// Split the guard off the low end of `memory` and the bytes past the
    /// last whole stack element off its high end, and paint the rest, the
    /// canary and the stack proper, with `PAINT_BYTE`. `memory` starts
    /// aligned to `StackAlignment` and holds the reserved span.
    fn paint(memory: &'static mut [u8]) -> StackRefMut {
        let (_guard, memory) = memory.split_at_mut(GUARD_SIZE);
        let len = CANARY_SIZE + (memory.len() - CANARY_SIZE) / ELEMENT_SIZE * ELEMENT_SIZE;
        let (memory, _tail) = memory.split_at_mut(len);
        memory.fill(PAINT_BYTE);
        StackRefMut { memory }
    }

    /// Whether the canary still holds the paint; `false` once an overflow
    /// of the stack proper wrote it. Always `true` on a stack the khal
    /// checks, whose overflow faults.
    pub fn is_alive(&self) -> bool {
        STACK_GUARD_SIZE.is_some() || self.memory.first_chunk() == Some(&[PAINT_BYTE; CANARY_SIZE])
    }

    pub const fn bottom_ptr(&self) -> *const u8 {
        self.memory.as_ptr_range().end
    }

    pub const fn size(&self) -> usize {
        self.memory.len() - CANARY_SIZE
    }

    pub const fn alloc_size(&self) -> usize {
        self.size() + RESERVED_SIZE
    }

    /// The most bytes of the stack in use since `init`: its size less the
    /// words at its low end that still hold the paint. A word written with
    /// the paint's value at the deepest point counts as unused. O(n) in
    /// the unused words. The stack's user writes the stack through its
    /// stack pointer, behind this reference: on another core, the reads
    /// race those writes and the result is a best-effort reading.
    pub fn peak_used(&self) -> usize {
        let words = self.memory.as_ptr().wrapping_add(CANARY_SIZE) as *const u32;
        let count = self.size() / WORD_SIZE;
        let mut unused = 0;
        // SAFETY: for `unused < count`, `words.add(unused)` lies inside the
        // stack's `size()` bytes, aligned to `StackAlignment`, which holds
        // whole words. Volatile: the stack's user writes the words through
        // its stack pointer, which the compiler does not see.
        while unused < count && unsafe { words.add(unused).read_volatile() } == PAINT_WORD {
            unused += 1;
        }
        self.size() - unused * WORD_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: usize = 2048;

    /// The canary holds the paint until a write below the stack proper.
    /// A stack the khal checks has no canary and stays alive.
    #[test_case]
    fn a_write_below_the_stack_kills_the_canary() {
        static STACK: Stack<SIZE> = Stack::new();
        let stack = STACK.init();
        assert!(stack.is_alive());
        if let Some(highest) = CANARY_SIZE.checked_sub(1) {
            let canary = stack.memory.as_mut_ptr();
            // SAFETY: the canary's highest byte, below the stack proper;
            // no context runs on this stack.
            unsafe { canary.add(highest).write_volatile(0) };
            assert!(!stack.is_alive());
        }
    }

    /// `peak_used` counts the words from the deepest one written up to
    /// the high end.
    #[test_case]
    fn peak_used_measures_the_deepest_write() {
        static STACK: Stack<SIZE> = Stack::new();
        let stack = STACK.init();
        assert_eq!(stack.peak_used(), 0);

        let size = stack.size();
        let low = stack.memory[CANARY_SIZE..].as_mut_ptr();
        // SAFETY: the offsets lie inside the stack's `size()` bytes above
        // `low`; no context runs on this stack.
        unsafe {
            let high = low.add(size);
            high.sub(4).write_volatile(0);
            assert_eq!(stack.peak_used(), 4);
            high.sub(301).write_volatile(1);
            assert_eq!(stack.peak_used(), 304);
            high.sub(size).write_volatile(2);
        }
        assert_eq!(stack.peak_used(), size);
    }
}
