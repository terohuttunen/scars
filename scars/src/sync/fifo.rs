//! Bounded single-threaded ring buffer shared by the blocking
//! [`Channel`](crate::sync::channel) and the async
//! [`AsyncChannel`](crate::sync::async_channel). The slots are a storage
//! `S`: an inline array, or a `'static` slice the ring borrows from its
//! owner. Mutual exclusion is the caller's responsibility (a `Protected`
//! for the blocking channel, the executor's cooperative poll for the
//! async one).

use core::borrow::BorrowMut;
use core::marker::PhantomData;
use core::mem::MaybeUninit;

pub struct FIFO<T, S: BorrowMut<[MaybeUninit<T>]>> {
    // Where new data can be written (unless full)
    head: usize,

    // Where data can be read from (unless empty)
    tail: usize,

    // how many entries out of the capacity has been used
    used: usize,

    /// The slots; their count is the capacity. Live from `tail` for
    /// `used` slots, wrapping.
    slots: S,

    _item: PhantomData<T>,
}

// Function to push into slice, in order to avoid monomorphization
// with respect to CAPACITY.
#[inline(never)]
fn push_to_slice<T>(
    head: &mut usize,
    used: &mut usize,
    fifo: &mut [MaybeUninit<T>],
    item: T,
) -> Result<(), T> {
    // Make sure there is a free slot; if not, hand the item back.
    if *used == fifo.len() {
        return Err(item);
    }

    // Write value to a free slot pointed by `head`
    let _ = fifo[*head].write(item);

    // Advance head-pointer with a wrap-around
    *head = (*head + 1) % fifo.len();

    *used += 1;

    Ok(())
}

// Function to pop from slice, in order to avoid monomorphization
// with respect to CAPACITY.
#[inline(never)]
fn pop_from_slice<T>(tail: &mut usize, used: &mut usize, fifo: &[MaybeUninit<T>]) -> Option<T> {
    if *used == 0 {
        return None;
    }

    let item = unsafe { fifo[*tail].assume_init_read() };

    *tail = (*tail + 1) % fifo.len();

    *used -= 1;

    Some(item)
}

impl<T, const CAPACITY: usize> FIFO<T, [MaybeUninit<T>; CAPACITY]> {
    /// Fails compilation where evaluated for a zero `CAPACITY`, a ring
    /// that is always full.
    const CAPACITY_NONZERO: () = assert!(CAPACITY > 0, "FIFO CAPACITY must be at least 1");

    /// An empty ring of `CAPACITY` inline slots. `CAPACITY` must be at
    /// least 1; zero fails to compile.
    pub const fn new() -> Self {
        let () = Self::CAPACITY_NONZERO;
        FIFO {
            head: 0,
            tail: 0,
            used: 0,
            slots: [const { MaybeUninit::uninit() }; CAPACITY],
            _item: PhantomData,
        }
    }
}

#[cfg(feature = "multithreading")]
impl<T> FIFO<T, &'static mut [MaybeUninit<T>]> {
    /// An empty ring over `slots`.
    pub(crate) const fn from_slice(slots: &'static mut [MaybeUninit<T>]) -> Self {
        FIFO {
            head: 0,
            tail: 0,
            used: 0,
            slots,
            _item: PhantomData,
        }
    }

    /// A ring over no slots: `push` hands every item back and `pop`
    /// finds none.
    pub(crate) const fn empty_slice() -> Self {
        Self::from_slice(&mut [])
    }
}

impl<T, S: BorrowMut<[MaybeUninit<T>]>> FIFO<T, S> {
    /// Append `item`. Returns it in `Err` if the ring is full.
    #[inline]
    pub fn push(&mut self, item: T) -> Result<(), T> {
        push_to_slice(
            &mut self.head,
            &mut self.used,
            self.slots.borrow_mut(),
            item,
        )
    }

    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        pop_from_slice(&mut self.tail, &mut self.used, self.slots.borrow())
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.slots.borrow().len()
    }

    #[inline]
    pub fn used(&self) -> usize {
        self.used
    }

    #[inline]
    pub fn free(&self) -> usize {
        self.capacity() - self.used
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.used == 0
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.used == self.capacity()
    }
}

impl<T, S: BorrowMut<[MaybeUninit<T>]>> Drop for FIFO<T, S> {
    fn drop(&mut self) {
        while self.pop().is_some() {}
    }
}
