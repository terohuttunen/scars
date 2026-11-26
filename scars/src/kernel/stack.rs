//! Thread stacks. [`Stack::init`] paints a [`Stack<SIZE>`] static with
//! `PAINT_BYTE` and splits it into a canary at its low end and the stack
//! proper, aligned to the khal's `StackAlignment`, which grows down from
//! [`StackRefMut::bottom_ptr`].
//!
//! The canary holds the paint until an overflow writes it, which
//! [`StackRefMut::is_alive`] checks. The painted words left at the low
//! end of the stack proper bound the deepest use of the stack, which
//! [`StackRefMut::peak_used`] measures.

use crate::kernel::hal::{MIN_STACK_SIZE, StackAlignment};
use aligned::Aligned;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use static_cell::ConstStaticCell;

const ELEMENT_SIZE: usize = core::mem::align_of::<StackAlignment>();

const CANARY_SIZE: usize = if ELEMENT_SIZE > 16 { ELEMENT_SIZE } else { 16 };

/// The byte `init` paints the canary and the stack proper with.
const PAINT_BYTE: u8 = 0xA5;
/// A word of `PAINT_BYTE`s, the unit `peak_used` scans in.
const PAINT_WORD: u32 = u32::from_ne_bytes([PAINT_BYTE; 4]);
const WORD_SIZE: usize = core::mem::size_of::<u32>();

/// The canary's words, which `is_alive` compares at once.
const CANARY_WORDS: usize = CANARY_SIZE / WORD_SIZE;

/// A stack element holds whole paint words.
const _: () = assert!(ELEMENT_SIZE % WORD_SIZE == 0);

#[allow(dead_code)]
#[derive(Clone, Copy)]
struct StackElement(Aligned<StackAlignment, [MaybeUninit<u8>; ELEMENT_SIZE]>);

impl StackElement {
    pub const fn size() -> usize {
        ELEMENT_SIZE
    }
}

pub struct Stack<const SIZE: usize>(
    ConstStaticCell<Aligned<StackAlignment, [MaybeUninit<u8>; SIZE]>>,
);

impl<const SIZE: usize> Stack<SIZE> {
    /// `SIZE` holds the canary and, in whole stack elements behind it,
    /// the khal's `MIN_STACK_SIZE`; `new` evaluates it.
    const SIZE_HOLDS_MINIMUM: () = assert!(
        SIZE >= CANARY_SIZE && (SIZE - CANARY_SIZE) / ELEMENT_SIZE * ELEMENT_SIZE >= MIN_STACK_SIZE,
        "Stack SIZE must hold the canary and the khal's MIN_STACK_SIZE"
    );

    /// A stack of `SIZE` bytes. `SIZE` holds the canary that `init`
    /// splits off the front of the allocation, 16 bytes or one stack
    /// element where that is larger, and behind it the khal's
    /// `MIN_STACK_SIZE` in whole stack elements; a smaller `SIZE` fails
    /// to compile.
    pub const fn new() -> Stack<SIZE> {
        let () = Self::SIZE_HOLDS_MINIMUM;
        Stack(ConstStaticCell::new(Aligned([MaybeUninit::uninit(); SIZE])))
    }

    /// Paint the stack and split it into the canary and the stack
    /// proper. Panics on a second call.
    pub fn init(&'static self) -> StackRefMut {
        StackRefMut::paint(&mut self.0.take()[..])
    }
}

/// `Stack::new` rejects a `SIZE` below the canary.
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
    canary: &'static mut [u32; CANARY_WORDS],
    stack: &'static mut [StackElement],
}

impl StackRefMut {
    /// Paint `memory` with `PAINT_BYTE` and split it into the canary and
    /// the stack proper, in whole stack elements. `memory` starts aligned
    /// to `StackAlignment` and holds the canary.
    fn paint(memory: &'static mut [MaybeUninit<u8>]) -> StackRefMut {
        for byte in memory.iter_mut() {
            byte.write(PAINT_BYTE);
        }
        // SAFETY: the loop initialized every byte of `memory`.
        let memory = unsafe { &mut *(memory as *mut [MaybeUninit<u8>] as *mut [u8]) };
        let (canary, stack) = memory.split_at_mut(CANARY_SIZE);
        // SAFETY: `canary` is the first `CANARY_SIZE` initialized bytes of
        // `memory`, aligned to `StackAlignment`, which holds whole words:
        // `CANARY_WORDS` words, valid at any value.
        let canary = unsafe { &mut *(canary.as_mut_ptr() as *mut [u32; CANARY_WORDS]) };
        // SAFETY: a `StackElement` is bytes, valid at any value, so any
        // aligned run of initialized bytes is a valid element.
        // `CANARY_SIZE` is a multiple of `ELEMENT_SIZE`, so `stack` starts
        // aligned and the prefix is empty; the suffix drops a partial
        // element.
        let (_prefix, stack, _suffix) = unsafe { stack.align_to_mut::<StackElement>() };
        StackRefMut { canary, stack }
    }

    /// Whether the canary still holds the paint; `false` once an overflow
    /// of the stack proper wrote it.
    pub fn is_alive(&self) -> bool {
        *self.canary == [PAINT_WORD; CANARY_WORDS]
    }

    pub const fn bottom_ptr(&self) -> *const u8 {
        unsafe { self.stack.as_ptr().add(self.stack.len()) as *const _ }
    }

    pub const fn size(&self) -> usize {
        self.stack.len() * StackElement::size()
    }

    pub const fn alloc_size(&self) -> usize {
        self.size() + CANARY_SIZE
    }

    /// The most bytes of the stack in use since `init`: its size less the
    /// words at its low end that still hold the paint. A word written with
    /// the paint's value at the deepest point counts as unused. O(n) in
    /// the unused words. The stack's user writes the stack through its
    /// stack pointer, behind this reference: on another core, the reads
    /// race those writes and the result is a best-effort reading.
    pub fn peak_used(&self) -> usize {
        let words = self.stack.as_ptr() as *const u32;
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
    #[test_case]
    fn a_write_below_the_stack_kills_the_canary() {
        static STACK: Stack<SIZE> = Stack::new();
        let stack = STACK.init();
        assert!(stack.is_alive());
        let canary = stack.canary.as_mut_ptr() as *mut u8;
        // SAFETY: the canary's highest byte, below the stack proper; no
        // context runs on this stack.
        unsafe { canary.add(CANARY_SIZE - 1).write_volatile(0) };
        assert!(!stack.is_alive());
    }

    /// `peak_used` counts the words from the deepest one written up to
    /// the high end.
    #[test_case]
    fn peak_used_measures_the_deepest_write() {
        static STACK: Stack<SIZE> = Stack::new();
        let stack = STACK.init();
        assert_eq!(stack.peak_used(), 0);

        let size = stack.size();
        let low = stack.stack.as_mut_ptr() as *mut u8;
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
