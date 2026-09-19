use crate::cell::refcell::BorrowRef;

/// RAII shared-borrow guard returned by [`super::StorageListHead::borrow`] /
/// [`super::LocalStorage::borrow`]. Derefs to `&T`. Holds a shared
/// borrow of the entry until dropped.
pub struct LocalRef<'h, T: 'static> {
    pub(super) value: &'h T,
    /// Dropped with the guard; releases the entry's shared borrow.
    #[allow(dead_code)]
    pub(super) borrow: BorrowRef<'static>,
}

impl<T: 'static> core::ops::Deref for LocalRef<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        self.value
    }
}

/// RAII exclusive-borrow guard returned by
/// [`super::StorageListHead::borrow_mut`] /
/// [`super::LocalStorage::borrow_mut`]. Derefs to `&mut T`. Holds an
/// exclusive borrow of the entry until dropped.
pub struct LocalRefMut<'h, T: 'static> {
    pub(super) value: &'h mut T,
    /// Dropped with the guard; releases the entry's exclusive borrow.
    #[allow(dead_code)]
    pub(super) borrow: BorrowRef<'static>,
}

impl<T: 'static> core::ops::Deref for LocalRefMut<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        self.value
    }
}

impl<T: 'static> core::ops::DerefMut for LocalRefMut<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        self.value
    }
}

#[cfg(test)]
mod tests {
    use super::super::cell::ConstLocalCell;
    use super::super::list::StorageListHead;

    #[test_case]
    fn borrow_basic() {
        static CELL: ConstLocalCell<u32> = ConstLocalCell::new(7);
        let head = StorageListHead::new();
        head.put(CELL.take());

        // borrow + Deref
        {
            let r = head.borrow::<u32>().unwrap();
            assert_eq!(*r, 7);
        }
        // After drop, the value is reachable again.
        assert_eq!(head.get::<u32>(), Some(7));
    }

    #[test_case]
    fn borrow_mut_basic_and_persists() {
        static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
        let head = StorageListHead::new();
        head.put(CELL.take());

        {
            let mut g = head.borrow_mut::<u32>().unwrap();
            *g += 100;
        }
        assert_eq!(head.get::<u32>(), Some(100));
    }

    #[test_case]
    fn borrow_shares_with_other_readers() {
        static CELL: ConstLocalCell<u32> = ConstLocalCell::new(5);
        let head = StorageListHead::new();
        head.put(CELL.take());

        let g = head.borrow::<u32>().unwrap();

        // The entry is present and readable while the guard is alive.
        assert!(head.contains::<u32>());
        assert_eq!(head.get::<u32>(), Some(5));
        assert!(head.as_ptr::<u32>().is_some());
        assert_eq!(head.with::<u32, _>(|v| *v), Some(5));
        let g2 = head.borrow::<u32>().unwrap();
        assert_eq!(*g2, 5);
        drop(g2);

        assert_eq!(*g, 5);
        drop(g);

        // Once every guard is dropped, exclusive access resumes.
        assert_eq!(head.set::<u32>(6), Ok(()));
        assert_eq!(head.with_mut::<u32, _>(|v| *v), Some(6));
        let mut m = head.borrow_mut::<u32>().unwrap();
        *m = 7;
        drop(m);
        assert_eq!(head.get::<u32>(), Some(7));
    }

    #[test_case]
    fn borrow_mut_releases_the_exclusive_borrow() {
        static CELL: ConstLocalCell<u32> = ConstLocalCell::new(5);
        let head = StorageListHead::new();
        head.put(CELL.take());

        let g = head.borrow_mut::<u32>().unwrap();
        assert!(head.contains::<u32>());
        assert!(head.as_ptr::<u32>().is_some());
        drop(g);

        assert!(head.remove::<u32>().is_some());
        assert!(!head.contains::<u32>());
    }

    #[test_case]
    fn borrow_mut_does_not_block_other_types() {
        struct A(u32);
        struct B(u32);
        static A_CELL: ConstLocalCell<A> = ConstLocalCell::new(A(1));
        static B_CELL: ConstLocalCell<B> = ConstLocalCell::new(B(2));
        let head = StorageListHead::new();
        head.put(A_CELL.take());
        head.put(B_CELL.take());

        let mut a = head.borrow_mut::<A>().unwrap();
        a.0 = 11;
        // B is independent — both kinds of access work.
        let b = head.borrow::<B>().unwrap();
        assert_eq!(b.0, 2);
        drop(b);
        head.with::<B, _>(|b| assert_eq!(b.0, 2));
        drop(a);

        assert_eq!(head.with::<A, _>(|a| a.0), Some(11));
    }

    #[test_case]
    fn borrow_returns_none_when_absent() {
        struct Missing;
        let head = StorageListHead::new();
        assert!(head.borrow::<Missing>().is_none());
        assert!(head.borrow_mut::<Missing>().is_none());
    }
}
