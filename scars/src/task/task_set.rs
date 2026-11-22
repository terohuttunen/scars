//! Static task storage for futures of different types.
//!
//! A [`TaskSet`] holds one cell per element of a tuple of future types.
//! A cell is claimed by the future type of its element, through
//! [`attach`](TaskSet::attach) or the [`TaskSlot`] that
//! [`slot_of`](TaskSet::slot_of) returns, or by index, through
//! [`alloc`](TaskSet::alloc) or [`slot`](TaskSet::slot); from the claim
//! on, it has the lifecycle of a [`TaskPool`](super::TaskPool) cell:
//! filled by [`TaskBuilder::attach`], and returned by the executor once
//! the task is finished and its handle dropped, or by the handle's drop
//! when the task was never spawned.
//!
//! The index is a const generic, and [`TaskAt`] is implemented for each
//! index below a tuple's arity, so an index at or past it fails to
//! compile. [`TaskOf`] pairs each index with its element's type; the
//! type selects the index when exactly one element has that type, and a
//! type shared by two elements leaves the index ambiguous, which fails to
//! compile until it is given.

use super::task_pool::TaskBuilder;
use super::{Task, TaskAlloc, TaskHandle};
use crate::tuple::for_each_arity;

use core::cell::UnsafeCell;
use core::future::Future;
use core::ptr::NonNull;

mod sealed {
    /// Supertrait of [`TaskTuple`](super::TaskTuple), and so of
    /// [`TaskAt`](super::TaskAt) and [`TaskOf`](super::TaskOf),
    /// implemented by the tuples of this module. A type outside the crate
    /// implements none of them.
    pub trait Sealed {}
}

/// A tuple of future types, `(F0,)` through `(F0, …, F11)`, with one
/// task cell per element. Sealed: [`TaskSet`] claims the cell that
/// [`TaskAt::cell`] returns.
pub trait TaskTuple: sealed::Sealed {
    /// One `UnsafeCell<Task<F>>` per element, in tuple order.
    type Cells;

    /// The cells with every task `FREE`.
    const INIT: Self::Cells;
}

/// Element `I` of a [`TaskTuple`]. Implemented for each index below the
/// arity of every tuple [`TaskTuple`] is implemented for.
pub trait TaskAt<const I: usize>: TaskTuple {
    type Future: Future;

    /// The cell of element `I`.
    fn cell(cells: &Self::Cells) -> NonNull<Task<Self::Future>>;
}

/// Element `I` of a [`TaskTuple`] has the future type `F`.
///
/// A bound `Fs: TaskOf<F, I>` with `F` known and `I` free selects `I`:
/// the impls for one tuple differ in `I`, and each fixes `F` to its
/// element's type, so `F` matches one of them when exactly one element
/// has that type. A type shared by two elements matches two, and the
/// bound is ambiguous.
pub trait TaskOf<F: Future, const I: usize>: TaskAt<I, Future = F> {}

/// Static storage for one task per element of `Fs`.
///
/// Cells are claimed by index, so a set of two futures of the same type
/// has two distinct cells. The contexts a future may cross are those of
/// [`TaskPool`](super::TaskPool): a spawn through a handle usable from
/// another context requires `F: Send`.
pub struct TaskSet<Fs: TaskTuple> {
    cells: Fs::Cells,
}

impl<Fs: TaskTuple> TaskSet<Fs> {
    pub const fn new() -> TaskSet<Fs> {
        TaskSet { cells: Fs::INIT }
    }

    /// Handle to cell `I`, which claims it through
    /// [`TaskAlloc::alloc`]. Any context.
    pub fn slot<const I: usize>(&'static self) -> TaskSlot<<Fs as TaskAt<I>>::Future>
    where
        Fs: TaskAt<I>,
    {
        TaskSlot {
            task: <Fs as TaskAt<I>>::cell(&self.cells),
        }
    }

    /// Claim cell `I`. `None` while the task in it is live. Any context.
    pub fn alloc<const I: usize>(&'static self) -> Option<TaskBuilder<<Fs as TaskAt<I>>::Future>>
    where
        Fs: TaskAt<I>,
    {
        self.slot::<I>().alloc()
    }

    /// Handle to the cell of the element of type `F`; `I` is inferred, see
    /// [`TaskOf`]. Any context.
    pub fn slot_of<F: Future + 'static, const I: usize>(&'static self) -> TaskSlot<F>
    where
        Fs: TaskOf<F, I>,
    {
        self.slot::<I>()
    }

    /// Claim the cell of the element of type `F`, the type `future`
    /// returns, and build the future into it; `I` is inferred, see
    /// [`TaskOf`]. `None` while the task in the cell is live, in which case
    /// `future` is not called. Any context.
    pub fn attach<F: Future + 'static, const I: usize>(
        &'static self,
        future: impl FnOnce() -> F,
    ) -> Option<TaskHandle<F>>
    where
        Fs: TaskOf<F, I>,
    {
        self.slot::<I>().attach(future)
    }
}

// SAFETY: as for `TaskPool`: access to a cell is serialized by its state
// word, which `claim` takes; the executor and the handle each touch the
// cell only in the lifecycles that grant them access, and the future
// crosses contexts only through the spawns that require `F: Send`.
unsafe impl<Fs: TaskTuple> Sync for TaskSet<Fs> {}

/// One cell of a [`TaskSet`]. `Copy`, so a set's cell can be named
/// once and claimed from anywhere.
pub struct TaskSlot<F: Future + 'static> {
    /// The cell. A pointer: the cell's control block is read by stale
    /// wakers at any time, so no reference into it is held.
    task: NonNull<Task<F>>,
}

impl<F: Future> Clone for TaskSlot<F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<F: Future> Copy for TaskSlot<F> {}

// SAFETY: the slot is a pointer to a `'static` cell whose only access
// through it, `alloc`, is the atomic claim of the state word.
unsafe impl<F: Future> Send for TaskSlot<F> {}
unsafe impl<F: Future> Sync for TaskSlot<F> {}

impl<F: Future> TaskAlloc for TaskSlot<F> {
    type Future = F;

    /// Claim the cell. `None` while the task in it is live.
    fn alloc(self) -> Option<TaskBuilder<F>> {
        // SAFETY: `task` is a set cell.
        unsafe { Task::claim(self.task.as_ptr()) }
            // SAFETY: `claim` succeeded, so this context holds the claim.
            .then(|| unsafe { TaskBuilder::new(self.task) })
    }
}

/// `TaskTuple` and its `Sealed` supertrait for one tuple arity, and
/// `TaskAt<I>` and `TaskOf<F, I>` for each of its indices. The
/// attributes go on the `TaskTuple` impl; the per-index impls are
/// hidden, see [`for_each_arity!`]. The `@at` arm walks the
/// `index type` pairs, carrying the whole tuple for the impl headers.
macro_rules! impl_task_tuple {
    ([$(#[$attr:meta])*] $($idx:tt $F:ident),+) => {
        impl<$($F: Future),+> sealed::Sealed for ($($F,)+) {}

        $(#[$attr])*
        impl<$($F: Future),+> TaskTuple for ($($F,)+) {
            type Cells = ($(UnsafeCell<Task<$F>>,)+);

            const INIT: Self::Cells = ($(UnsafeCell::new(Task::<$F>::INITIALIZER),)+);
        }

        impl_task_tuple!(@at ($($idx $F),+); $($idx $F),+);
    };
    (@at ($($all_idx:tt $all:ident),+); $idx:tt $F:ident $(, $rest_idx:tt $rest:ident)*) => {
        #[doc(hidden)]
        impl<$($all: Future),+> TaskAt<$idx> for ($($all,)+) {
            type Future = $F;

            fn cell(cells: &Self::Cells) -> NonNull<Task<$F>> {
                NonNull::from(&cells.$idx).cast()
            }
        }

        #[doc(hidden)]
        impl<$($all: Future),+> TaskOf<$F, $idx> for ($($all,)+) {}

        impl_task_tuple!(@at ($($all_idx $all),+); $($rest_idx $rest),*);
    };
    (@at ($($all_idx:tt $all:ident),+);) => {};
}

for_each_arity!(impl_task_tuple; 0 F, 1 F1, 2 F2, 3 F3, 4 F4, 5 F5, 6 F6, 7 F7, 8 F8, 9 F9, 10 F10, 11 F11);

/// A type outside the crate implements neither `TaskTuple` nor `TaskAt`:
/// `TaskSet` claims the cell `TaskAt::cell` returns.
///
/// ```compile_fail,E0277
/// #![no_std]
/// #![no_main]
///
/// use core::future::Ready;
/// use scars::task::{Task, TaskAt, TaskSet, TaskTuple};
///
/// struct Forged;
///
/// impl TaskTuple for Forged {
///     type Cells = ();
///
///     const INIT: () = ();
/// }
///
/// impl TaskAt<0> for Forged {
///     type Future = Ready<()>;
///
///     fn cell(_cells: &()) -> core::ptr::NonNull<Task<Ready<()>>> {
///         core::ptr::NonNull::dangling()
///     }
/// }
///
/// static SET: TaskSet<Forged> = TaskSet::new();
///
/// #[unsafe(no_mangle)]
/// fn claim() {
///     let _ = SET.alloc::<0>();
/// }
/// ```
#[cfg(doctest)]
struct SealedTaskTuple;

#[cfg(test)]
mod tests {
    use super::*;
    use core::pin::Pin;
    use core::task::{Context, Poll};

    struct ReadyWith(u32);

    impl Future for ReadyWith {
        type Output = u32;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<u32> {
            Poll::Ready(self.0)
        }
    }

    struct NeverReady;

    impl Future for NeverReady {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            Poll::Pending
        }
    }

    /// A claimed cell is held until the builder is dropped; the other
    /// cells are unaffected.
    #[test_case]
    fn a_cell_is_claimed_by_its_index_alone() {
        static SET: TaskSet<(ReadyWith, NeverReady)> = TaskSet::new();

        let first = SET.alloc::<0>().unwrap();
        assert!(SET.alloc::<0>().is_none());

        let second = SET.alloc::<1>().unwrap();
        assert!(SET.alloc::<1>().is_none());

        drop(first);
        assert!(SET.alloc::<0>().is_some());
        assert!(SET.alloc::<1>().is_none());

        drop(second);
        assert!(SET.alloc::<1>().is_some());
    }

    /// Two elements of one type have distinct cells.
    #[test_case]
    fn elements_of_one_type_have_their_own_cells() {
        static SET: TaskSet<(NeverReady, NeverReady)> = TaskSet::new();

        let first = SET.alloc::<0>().unwrap();
        assert!(SET.alloc::<1>().is_some());
        drop(first);
    }

    /// A slot names its cell for as long as the set exists, and claims
    /// it like `alloc`.
    #[test_case]
    fn a_slot_claims_the_cell_it_names() {
        static SET: TaskSet<(ReadyWith,)> = TaskSet::new();

        let slot = SET.slot::<0>();
        let copy = slot;

        let builder = slot.alloc().unwrap();
        assert!(copy.alloc().is_none());
        assert!(SET.alloc::<0>().is_none());

        drop(builder);
        assert!(copy.alloc().is_some());
    }

    /// A future type held by one element selects that element's cell,
    /// whichever position it has.
    #[test_case]
    fn a_unique_future_type_selects_its_cell() {
        static SET: TaskSet<(NeverReady, ReadyWith)> = TaskSet::new();

        let by_type = SET.attach(|| ReadyWith(5)).unwrap();
        assert!(SET.alloc::<1>().is_none());
        assert!(SET.alloc::<0>().is_some());

        drop(by_type);
        let slot: TaskSlot<ReadyWith> = SET.slot_of();
        let by_slot = slot.attach(|| ReadyWith(6)).unwrap();
        assert!(SET.attach(|| ReadyWith(7)).is_none());
        drop(by_slot);
    }

    /// The handle of an attached, never-spawned task frees the cell on
    /// drop.
    #[test_case]
    fn an_unspawned_task_frees_its_cell_when_the_handle_drops() {
        static SET: TaskSet<(ReadyWith,)> = TaskSet::new();

        let handle = SET.alloc::<0>().unwrap().attach(|| ReadyWith(3));
        assert!(SET.alloc::<0>().is_none());

        drop(handle);
        assert!(SET.alloc::<0>().is_some());
    }
}
