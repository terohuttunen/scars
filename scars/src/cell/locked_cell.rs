pub use super::{BorrowError, BorrowMutError};
pub use crate::cell::pincell::{PinRef, PinRefMut};
pub use crate::cell::refcell::{BorrowFlag, BorrowRef};
use crate::runtime_error;
use crate::sync::{NestingLock, Once};
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::ops::{Deref, DerefMut};
use core::pin::Pin;

#[repr(transparent)]
pub struct LockedCell<T: ?Sized, L: NestingLock> {
    _phantom: PhantomData<L>,
    value: UnsafeCell<T>,
}

unsafe impl<T: ?Sized, L: NestingLock> Send for LockedCell<T, L>
where
    T: Send,
    L: Send,
{
}

// SAFETY: a key of `L` witnesses that `L` is held on the calling core, so
// one context at a time reaches the value on that core. `replace` moves
// the value out to the calling context, hence `T: Send`.
unsafe impl<T: ?Sized, L: NestingLock> Sync for LockedCell<T, L>
where
    T: Send,
    L: Sync,
{
}

impl<T, L: NestingLock> LockedCell<T, L> {
    #[inline]
    pub const fn new(value: T) -> LockedCell<T, L> {
        LockedCell {
            _phantom: PhantomData,
            value: UnsafeCell::new(value),
        }
    }

    #[inline]
    pub fn get(&self, _key: L::Key<'_>) -> T
    where
        T: Copy,
    {
        let inner = unsafe { &*self.value.get() };
        *inner
    }

    #[inline]
    pub fn set(&self, key: L::Key<'_>, value: T) {
        let old = self.replace(key, value);
        drop(old);
    }

    #[inline]
    pub fn replace(&self, _key: L::Key<'_>, value: T) -> T {
        let inner = unsafe { &mut *self.value.get() };
        core::mem::replace(inner, value)
    }
}

impl<T: Copy, L: NestingLock> LockedCell<T, L> {
    #[inline]
    pub fn update<F>(&self, key: L::Key<'_>, f: F) -> T
    where
        F: FnOnce(T) -> T,
    {
        let old = self.get(key);
        let new = f(old);
        self.set(key, new);
        new
    }
}

impl<T: ?Sized, L: NestingLock> LockedCell<T, L> {
    #[inline]
    pub const fn as_ptr(&self) -> *mut T {
        self.value.get()
    }

    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    #[inline]
    pub fn from_mut(t: &mut T) -> &LockedCell<T, L> {
        unsafe { &*(t as *mut T as *const LockedCell<T, L>) }
    }
}

impl<T: Default, L: NestingLock> LockedCell<T, L> {
    pub fn take(&self, key: L::Key<'_>) -> T {
        self.replace(key, Default::default())
    }
}

impl<T: Default, L: NestingLock> Default for LockedCell<T, L> {
    #[inline]
    fn default() -> LockedCell<T, L> {
        LockedCell::new(Default::default())
    }
}

impl<T, L: NestingLock> From<T> for LockedCell<T, L> {
    fn from(t: T) -> LockedCell<T, L> {
        LockedCell::new(t)
    }
}

impl<T, L: NestingLock> LockedCell<[T], L> {
    pub fn as_slice_of_cells(&self) -> &[LockedCell<T, L>] {
        // SAFETY: `LockedCell<T, L>` has the same memory layout as `T`
        unsafe { &*(self as *const LockedCell<[T], L> as *const [LockedCell<T, L>]) }
    }
}

impl<T, L: NestingLock, const N: usize> LockedCell<[T; N], L> {
    pub fn as_array_of_cells(&self) -> &[LockedCell<T, L>; N] {
        // SAFETY: `LockedCell<T, L>` has the same memory layout as `T`
        unsafe { &*(self as *const LockedCell<[T; N], L> as *const [LockedCell<T, L>; N]) }
    }
}

pub struct LockedRefCell<T: ?Sized, L: NestingLock> {
    _phantom: PhantomData<L>,
    borrow: Cell<BorrowFlag>,
    value: UnsafeCell<T>,
}

impl<T, L: NestingLock> LockedRefCell<T, L> {
    pub const fn new(value: T) -> LockedRefCell<T, L> {
        LockedRefCell {
            _phantom: PhantomData,
            borrow: Cell::new(0),
            value: UnsafeCell::new(value),
        }
    }

    #[inline]
    pub fn replace<'key>(&'key self, key: L::Key<'key>, t: T) -> T {
        let mut dest = self.borrow_mut(key);
        core::mem::replace(&mut dest, t)
    }

    #[inline]
    pub fn replace_with<'key, F: FnOnce(&mut T) -> T>(&'key self, key: L::Key<'key>, f: F) -> T {
        let mut dest = self.borrow_mut(key);
        let replacement = f(&mut dest);
        core::mem::replace(&mut dest, replacement)
    }

    #[inline]
    pub fn swap<'key>(&'key self, key: L::Key<'key>, other: &'key Self) {
        if self.as_ptr() == other.as_ptr() {
            return;
        }

        let mut dest = self.borrow_mut(key);
        let mut other = other.borrow_mut(key);
        core::mem::swap(&mut dest, &mut other);
    }
}

impl<T: ?Sized, L: NestingLock> LockedRefCell<T, L> {
    #[inline]
    pub fn borrow<'key>(&'key self, _key: L::Key<'key>) -> Ref<'key, T> {
        let reference = unsafe { &*self.value.get() };
        let borrow_ref = BorrowRef::new_immutable(&self.borrow);
        Ref {
            reference,
            borrow_ref,
        }
    }

    #[inline]
    pub fn try_borrow<'key>(&'key self, _key: L::Key<'key>) -> Result<Ref<'key, T>, BorrowError> {
        if self.borrow.get() < 0 {
            return Err(BorrowError);
        }

        let reference = unsafe { &*self.value.get() };
        let borrow_ref = BorrowRef::new_immutable(&self.borrow);
        Ok(Ref {
            reference,
            borrow_ref,
        })
    }

    #[inline]
    pub fn borrow_mut<'key>(&'key self, _key: L::Key<'key>) -> RefMut<'key, T> {
        let reference = unsafe { &mut *self.value.get() };
        let borrow_ref = BorrowRef::new_mutable(&self.borrow);
        RefMut {
            reference,
            borrow_ref,
        }
    }

    #[inline]
    pub fn try_borrow_mut<'key>(
        &'key self,
        _key: L::Key<'key>,
    ) -> Result<RefMut<'key, T>, BorrowMutError> {
        if self.borrow.get() != 0 {
            return Err(BorrowMutError);
        }

        let reference = unsafe { &mut *self.value.get() };
        let borrow_ref = BorrowRef::new_mutable(&self.borrow);
        Ok(RefMut {
            reference,
            borrow_ref,
        })
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut T {
        self.value.get()
    }

    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

impl<T: Default, L: NestingLock> LockedRefCell<T, L> {
    pub fn take<'key>(&'key self, key: L::Key<'key>) -> T {
        self.replace(key, Default::default())
    }
}

unsafe impl<T: ?Sized, L: NestingLock> Send for LockedRefCell<T, L>
where
    T: Send,
    L: Send,
{
}

// SAFETY: a key of `L` witnesses that `L` is held on the calling core, so
// one context at a time reaches the value on that core. `replace` moves
// the value out to the calling context, hence `T: Send`.
unsafe impl<T: ?Sized, L: NestingLock> Sync for LockedRefCell<T, L>
where
    T: Send,
    L: Sync,
{
}

impl<T: Default, L: NestingLock> Default for LockedRefCell<T, L> {
    #[inline]
    fn default() -> LockedRefCell<T, L> {
        LockedRefCell::new(Default::default())
    }
}

impl<T, L: NestingLock> From<T> for LockedRefCell<T, L> {
    fn from(t: T) -> LockedRefCell<T, L> {
        LockedRefCell::new(t)
    }
}

pub struct Ref<'a, T: ?Sized> {
    reference: &'a T,
    borrow_ref: BorrowRef<'a>,
}

impl<'a, T: ?Sized> Ref<'a, T> {
    pub fn as_ref(&self) -> &T {
        self.reference
    }
}

impl<'a, T: ?Sized> Deref for Ref<'a, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.reference
    }
}

impl<'a, T: ?Sized> Clone for Ref<'a, T> {
    fn clone(&self) -> Ref<'a, T> {
        Ref {
            reference: self.reference,
            borrow_ref: BorrowRef::new_immutable(self.borrow_ref.0),
        }
    }
}

pub struct RefMut<'a, T: ?Sized> {
    reference: &'a mut T,
    // Never accessed, but needed here for its drop
    #[allow(dead_code)]
    borrow_ref: BorrowRef<'a>,
}

impl<'a, T: ?Sized> RefMut<'a, T> {
    pub fn as_ref(&self) -> &T {
        self.reference
    }

    pub fn as_mut(&mut self) -> &mut T {
        self.reference
    }
}

impl<'a, T: ?Sized> Deref for RefMut<'a, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.reference
    }
}

impl<'a, T: ?Sized> DerefMut for RefMut<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.reference
    }
}

pub struct LockedOnceCell<T, L: NestingLock> {
    once: Once,
    value: LockedCell<MaybeUninit<T>, L>,
    _phantom: PhantomData<(L, T)>,
}

impl<T, L: NestingLock> LockedOnceCell<T, L> {
    pub const fn new() -> LockedOnceCell<T, L> {
        LockedOnceCell {
            once: Once::new(),
            value: LockedCell::new(MaybeUninit::uninit()),
            _phantom: PhantomData,
        }
    }

    pub fn get(&self) -> Option<&T> {
        if self.once.is_completed() {
            let _key = unsafe { L::get_key_unchecked() };
            let value = unsafe { (&*self.value.as_ptr()).assume_init_ref() };
            Some(value)
        } else {
            None
        }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        if self.once.is_completed() {
            let _key = unsafe { L::get_key_unchecked() };
            let value = unsafe { (&mut *self.value.as_ptr()).assume_init_mut() };
            Some(value)
        } else {
            None
        }
    }

    pub fn set(&self, key: L::Key<'_>, value: T) -> Result<(), T> {
        // The closure takes the value when `call_once` runs it, so a value
        // left over is the losing call's.
        let mut value = Some(value);
        let _ = self.once.call_once(|| {
            if let Some(value) = value.take() {
                self.value.set(key, MaybeUninit::new(value));
            }
        });
        value.map_or(Ok(()), Err)
    }

    /// The value, initialized by `init` when the cell is unset. `init`
    /// runs inside the cell's initialization and returns into the cell. A
    /// call on the cell from inside `init` raises `LockAlreadyHeld`.
    pub fn get_or_init(&self, _key: L::Key<'_>, init: impl FnOnce() -> T) -> &T {
        if !self.once.is_completed() {
            let _ = self.once.call_once(|| {
                // SAFETY: the `call_once` that runs this closure is the
                // cell's one initialization, so the slot is uninitialized
                // and no reference to it exists; `_key` holds `L` against
                // every other context of the core.
                unsafe { (*self.value.as_ptr()).write(init()) };
            });
        }
        match self.get() {
            Some(value) => value,
            // `call_once` lost to an initialization still running. `L`
            // excludes every other context of the calling core that takes
            // it, and a core-typed `L` raises `WrongCore` on another core,
            // so the running one is this context's: `init` called again.
            None => runtime_error!(RuntimeError::LockAlreadyHeld),
        }
    }

    /// The value, if initialized. The cell is not dropped.
    pub fn into_inner(self) -> Option<T> {
        let this = ManuallyDrop::new(self);
        if this.once.is_completed() {
            // SAFETY: `is_completed` acquires the initializing write;
            // `this` is never dropped, so this is the value's one move.
            Some(unsafe { this.value.as_ptr().read().assume_init() })
        } else {
            None
        }
    }

    /// The value, if initialized, leaving the cell uninitialized.
    pub fn take(&mut self) -> Option<T> {
        core::mem::replace(self, Self::new()).into_inner()
    }
}

impl<T, L: NestingLock> Drop for LockedOnceCell<T, L> {
    fn drop(&mut self) {
        if self.once.is_completed() {
            // SAFETY: `is_completed` acquires the initializing write, and
            // `&mut self` excludes every other access.
            unsafe { self.value.get_mut().assume_init_drop() }
        }
    }
}

pub struct LockedPinRefCell<T: ?Sized, L: NestingLock> {
    _phantom: PhantomData<L>,
    borrow: Cell<BorrowFlag>,
    value: UnsafeCell<T>,
}

impl<T, L: NestingLock> LockedPinRefCell<T, L> {
    pub const fn new(value: T) -> LockedPinRefCell<T, L> {
        LockedPinRefCell {
            _phantom: PhantomData,
            borrow: Cell::new(0),
            value: UnsafeCell::new(value),
        }
    }

    #[inline]
    pub fn borrow<'key>(self: Pin<&'key Self>, _key: L::Key<'key>) -> PinRef<'key, T> {
        let reference = unsafe { Pin::map_unchecked(self, |s| &*s.value.get()) };
        let borrow_ref = BorrowRef::new_immutable(&self.get_ref().borrow);

        PinRef {
            reference,
            borrow_ref,
        }
    }

    #[inline]
    pub fn borrow_mut<'key>(self: Pin<&'key Self>, _key: L::Key<'key>) -> PinRefMut<'key, T> {
        let reference = unsafe { Pin::new_unchecked(&mut *self.value.get()) };
        let _borrow_ref = BorrowRef::new_mutable(&self.get_ref().borrow);

        PinRefMut {
            reference,
            _borrow_ref,
        }
    }

    #[inline]
    pub fn try_borrow_mut<'key>(
        self: Pin<&'key Self>,
        _key: L::Key<'key>,
    ) -> Result<PinRefMut<'key, T>, BorrowMutError> {
        if self.borrow.get() != 0 {
            return Err(BorrowMutError);
        }

        let reference = unsafe { Pin::new_unchecked(&mut *self.value.get()) };
        let _borrow_ref = BorrowRef::new_mutable(&self.get_ref().borrow);

        Ok(PinRefMut {
            reference,
            _borrow_ref,
        })
    }

    pub fn as_ptr(&self) -> *mut T {
        self.value.get()
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

unsafe impl<T: ?Sized, L: NestingLock> Send for LockedPinRefCell<T, L>
where
    T: Send,
    L: Send,
{
}

// SAFETY: a key of `L` witnesses that `L` is held on the calling core, so
// one context at a time reaches the value on that core. `borrow_mut` vends
// `&mut T` to the calling context, hence `T: Send`.
unsafe impl<T: ?Sized, L: NestingLock> Sync for LockedPinRefCell<T, L>
where
    T: Send,
    L: Sync,
{
}

impl<T: Default, L: NestingLock> Default for LockedPinRefCell<T, L> {
    #[inline]
    fn default() -> LockedPinRefCell<T, L> {
        LockedPinRefCell::new(Default::default())
    }
}

impl<T, L: NestingLock> From<T> for LockedPinRefCell<T, L> {
    fn from(t: T) -> LockedPinRefCell<T, L> {
        LockedPinRefCell::new(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::CorePreemptLock;
    use crate::sync::atomic::{AtomicU32, Ordering};

    static DROPS: AtomicU32 = AtomicU32::new(0);

    struct Counted(u32);

    impl Drop for Counted {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn set<T>(cell: &LockedOnceCell<T, CorePreemptLock>, value: T) {
        assert!(CorePreemptLock::with(|key| cell.set(key, value)).is_ok());
    }

    /// `get_or_init` builds the value once; a later call returns it and
    /// runs no `init`.
    #[test_case]
    fn get_or_init_builds_the_value_once() {
        let cell: LockedOnceCell<u32, CorePreemptLock> = LockedOnceCell::new();
        let runs = Cell::new(0u32);
        let init = |value| {
            runs.set(runs.get() + 1);
            value
        };
        let first = CorePreemptLock::with(|key| *cell.get_or_init(key, || init(7)));
        let second = CorePreemptLock::with(|key| *cell.get_or_init(key, || init(8)));
        assert_eq!((first, second, runs.get()), (7, 7, 1));
    }

    #[test_case]
    fn take_leaves_the_cell_uninitialized() {
        let mut cell: LockedOnceCell<u32, CorePreemptLock> = LockedOnceCell::new();
        assert_eq!(cell.take(), None);
        set(&cell, 7);
        assert_eq!(cell.take(), Some(7));
        assert_eq!(cell.get(), None);
        assert_eq!(cell.take(), None);
        set(&cell, 8);
        assert_eq!(cell.get(), Some(&8));
    }

    #[test_case]
    fn drop_runs_the_value_destructor_once() {
        let before = DROPS.load(Ordering::Relaxed);
        let cell: LockedOnceCell<Counted, CorePreemptLock> = LockedOnceCell::new();
        drop(cell);
        assert_eq!(DROPS.load(Ordering::Relaxed), before);

        let cell: LockedOnceCell<Counted, CorePreemptLock> = LockedOnceCell::new();
        set(&cell, Counted(1));
        drop(cell);
        assert_eq!(DROPS.load(Ordering::Relaxed), before + 1);
    }

    #[test_case]
    fn into_inner_moves_the_value_out() {
        let before = DROPS.load(Ordering::Relaxed);
        let cell: LockedOnceCell<Counted, CorePreemptLock> = LockedOnceCell::new();
        set(&cell, Counted(3));
        let value = cell.into_inner().expect("initialized");
        assert_eq!(DROPS.load(Ordering::Relaxed), before);
        assert_eq!(value.0, 3);
        drop(value);
        assert_eq!(DROPS.load(Ordering::Relaxed), before + 1);
    }
}
