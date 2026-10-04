use super::borrow::{LocalRef, LocalRefMut};
use super::cell::{ConstLocalCell, LocalCell, LocalHandle};
use super::list::{StorageListHead, StorageListNode};
use super::publish::Publish;
use crate::Priority;
use crate::kernel::hal::CoreId;
use crate::kernel::{Scheduler, scheduler::ExecutionContext};
use crate::sync::atomic::{AtomicPtr, Ordering};
use core::any::TypeId;

/// A context's local storage: a member of a storage group.
///
/// Every storage starts as the sole member of its own group and holds
/// that group's list. `share_with` merges two groups: the entries of one
/// move into the list of the other, and the emptied storage redirects to
/// the one that kept them. `head` follows the redirects to the group's
/// root, so every member resolves to the one list that holds every entry
/// the group's members ever linked. Groups only merge; a storage is
/// never split off again.
pub struct LocalStorage {
    /// The group's list while this storage is its root; empty once it
    /// redirects.
    owned: StorageListHead,
    /// Next storage towards the group's root; null at the root. Written
    /// by `share_with` during `init`; read by the member contexts, which
    /// run on the group's core. `Relaxed` suffices: on that core the
    /// store precedes the reads in program order, and for a group on
    /// another core the start of that core orders the store before them.
    redirect: AtomicPtr<LocalStorage>,
}

impl LocalStorage {
    pub const fn new() -> LocalStorage {
        LocalStorage {
            owned: StorageListHead::new(),
            redirect: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    /// The group's root: the member that holds the group's list. Bound
    /// by the length of the redirect chain, one hop per merge in which
    /// this member's root gave up its list.
    #[inline(never)]
    fn root(&self) -> &LocalStorage {
        let mut storage = self;
        loop {
            let next = storage.redirect.load(Ordering::Relaxed);
            if next.is_null() {
                return storage;
            }
            // SAFETY: `share_with` stores a redirect from a
            // `&'static LocalStorage`.
            storage = unsafe { &*next };
        }
    }

    /// The group's list.
    ///
    /// Crate-internal: user code reaches the namespace through
    /// [`LocalStorage`]'s static-dispatch methods (`get` / `with` /
    /// `publish` / etc.) or via [`StorageListHead::publish`] /
    /// [`StorageListHead::try_publish`] off a builder. Bypassing those
    /// to operate on the raw head is reserved for crate plumbing.
    #[inline(always)]
    pub(crate) fn head(&self) -> &StorageListHead {
        &self.root().owned
    }

    /// Merge this storage's group into `target`'s group. Every entry of
    /// this group moves to `target`'s group; afterwards the members of
    /// both resolve to one list. A no-op when the two are already in the
    /// same group. Panics if the two groups hold an entry of the same
    /// type. O(n) in the entries of this group.
    ///
    /// Init only: the merge is unsynchronized against the group's
    /// contexts.
    pub(crate) fn share_with(&self, target: &'static LocalStorage) {
        let from = self.root();
        let to = target.root();
        if core::ptr::eq(from, to) {
            return;
        }
        while let Some(node) = from.owned.pop_front() {
            to.owned.push_node(node);
        }
        from.redirect.store(
            to as *const LocalStorage as *mut LocalStorage,
            Ordering::Relaxed,
        );
    }

    // ---- Static dispatch: access storage of the currently executing context ----
    //
    // The execution-context dispatch lives in the non-generic
    // `current_head`. Per-`T` methods are thin wrappers that delegate to
    // the corresponding `StorageListHead` method, monomorphized per `T`
    // for the type-specific work (cast / read / write).

    /// Returns `true` if the current execution context's storage holds a
    /// value of type `T`.
    #[inline(always)]
    pub fn contains<T: 'static>() -> bool {
        Self::current_head().contains::<T>()
    }

    /// Returns a raw pointer to the stored `T` from the current
    /// execution context. See [`StorageListHead::as_ptr`].
    #[inline(always)]
    pub fn as_ptr<T: 'static>() -> Option<*mut T> {
        Self::current_head().as_ptr::<T>()
    }

    /// Read a `Copy` value out of the current context's storage.
    #[inline(always)]
    pub fn get<T: 'static + Copy>() -> Option<T> {
        Self::current_head().get::<T>()
    }

    /// Write `val` into the current context's stored `T`, dropping the
    /// previous value. Returns `Err(val)` if no entry of type `T` exists.
    #[inline(always)]
    pub fn set<T: 'static>(val: T) -> Result<(), T> {
        Self::current_head().set::<T>(val)
    }

    /// Write `val` into the current context's stored `T`, returning the
    /// previous value. Returns `Err(val)` if no entry of type `T` exists.
    #[inline(always)]
    pub fn replace<T: 'static>(val: T) -> Result<T, T> {
        Self::current_head().replace::<T>(val)
    }

    /// Run `f` with shared access to the current execution context's
    /// stored `T`. See [`StorageListHead::with`] for the borrow
    /// semantics.
    #[inline(always)]
    pub fn with<T: 'static, R>(f: impl FnOnce(&T) -> R) -> Option<R> {
        Self::current_head().with::<T, R>(f)
    }

    /// Run `f` with exclusive mutable access to the current execution
    /// context's stored `T`. See [`StorageListHead::with_mut`] for the
    /// borrow semantics.
    #[inline(always)]
    pub fn with_mut<T: 'static, R>(f: impl FnOnce(&mut T) -> R) -> Option<R> {
        Self::current_head().with_mut::<T, R>(f)
    }

    /// Link a previously-initialized cell into the current context's
    /// storage. Consumes the handle. Panics if a cell of type `T` is
    /// already present.
    #[inline(always)]
    pub fn put<T: 'static>(handle: LocalHandle<T>) {
        Self::current_push_node(handle.into_node());
    }

    /// Unlink the entry of type `T` from the current context's storage,
    /// returning its owning handle. Panics if `T` is borrowed. The cell
    /// stays initialized; the handle can be `put` here or into any
    /// other storage.
    #[inline(always)]
    pub fn remove<T: 'static>() -> Option<LocalHandle<T>> {
        let node = Self::current_unlink_by_key(TypeId::of::<T>())?;
        Some(LocalHandle::from_node(node))
    }

    /// Take and link a [`ConstLocalCell`] into the current context's
    /// storage in one step.
    #[inline(always)]
    pub fn put_take<T: 'static>(cell: &'static ConstLocalCell<T>) {
        let handle = cell.take();
        Self::current_push_node(handle.into_node());
    }

    /// Initialize a [`LocalCell`] with `val` and link it into the
    /// current context's storage in one step.
    #[inline(always)]
    pub fn put_init<T: 'static>(cell: &'static LocalCell<T>, val: T) {
        let handle = cell.init(val);
        Self::current_push_node(handle.into_node());
    }

    /// Initialize a [`LocalCell`] with `init()` and link it into the
    /// current context's storage in one step.
    #[inline(always)]
    pub fn put_init_with<T: 'static>(cell: &'static LocalCell<T>, init: impl FnOnce() -> T) {
        let handle = cell.init_with(init);
        Self::current_push_node(handle.into_node());
    }

    /// Borrow the current context's stored `T` for as long as the
    /// returned guard is alive. See [`StorageListHead::borrow`].
    #[inline(always)]
    pub fn borrow<T: 'static>() -> Option<LocalRef<'static, T>> {
        Self::current_head().borrow::<T>()
    }

    /// Mutably borrow the current context's stored `T` for as long as
    /// the returned guard is alive. See [`StorageListHead::borrow_mut`].
    #[inline(always)]
    pub fn borrow_mut<T: 'static>() -> Option<LocalRefMut<'static, T>> {
        Self::current_head().borrow_mut::<T>()
    }

    /// Publish `src` into the current execution context's storage.
    /// See [`StorageListHead::try_publish`].
    #[inline(always)]
    pub fn try_publish<P: Publish>(src: &'static P) -> Result<(), P::Error> {
        Self::current_head().try_publish(src)
    }

    /// Publish `src` into the current execution context's storage.
    /// Panics on failure. See [`StorageListHead::publish`].
    #[inline(always)]
    pub fn publish<P: Publish>(src: &'static P)
    where
        P::Error: core::fmt::Debug,
    {
        Self::current_head().publish(src);
    }

    // Non-generic dispatch helpers. Single copy regardless of how many
    // distinct types are stored. `#[inline(never)]` keeps them as one
    // standalone function each — without it, LLVM would inline them into
    // every per-`T` wrapper above, undoing the whole point of factoring
    // them out.

    #[inline(never)]
    fn current_head() -> &'static StorageListHead {
        match Scheduler::current_execution_context() {
            ExecutionContext::Interrupt(interrupt) => {
                interrupt.get_ref().current_local_storage().head()
            }
            ExecutionContext::Thread(thread) => thread.get_ref().local_storage.head(),
        }
    }

    #[inline(never)]
    fn current_push_node(node: &'static StorageListNode) {
        Self::current_head().push_node(node);
    }

    #[inline(never)]
    fn current_unlink_by_key(key: TypeId) -> Option<&'static StorageListNode> {
        Self::current_head().unlink_by_key(key)
    }
}

/// Token for a storage group at interrupt priority `PRIO` on core
/// `CORE`, produced by a [`SharedStorageProvider`] for the builder
/// joining the group. Both bounds matter: a group's members must run
/// mutually exclusively, which is the case for handlers at the same
/// priority pinned to the same core.
#[derive(Copy, Clone)]
pub struct SharedStorage<const PRIO: Priority, const CORE: CoreId> {
    storage: &'static LocalStorage,
}

impl<const PRIO: Priority, const CORE: CoreId> SharedStorage<PRIO, CORE> {
    /// Wrap `storage`; a [`StorageGroupMember`] vouches for `PRIO` and
    /// `CORE`.
    pub(crate) const fn from_storage(storage: &'static LocalStorage) -> Self {
        Self { storage }
    }

    pub(crate) const fn storage(&self) -> &'static LocalStorage {
        self.storage
    }
}

/// The crate-internal half of [`SharedStorageProvider`]: the builders
/// alone obtain a group's token.
///
/// # Safety
/// Every context reaching the storage of the returned token runs at
/// priority `PRIO` on core `CORE`.
pub(crate) unsafe trait StorageGroupMember<const PRIO: Priority, const CORE: CoreId> {
    fn shared_storage(&self) -> SharedStorage<PRIO, CORE>;
}

/// Source of a [`SharedStorage`] for same-priority, same-core storage
/// sharing, accepted by a builder's `share_storage_with`. Implemented
/// for references to the handles of interrupt handlers, event handlers
/// and event handler executors, and for `&'static` [`StorageGroup`].
#[allow(private_bounds)]
pub trait SharedStorageProvider<const PRIO: Priority, const CORE: CoreId>:
    StorageGroupMember<PRIO, CORE>
{
}

impl<const PRIO: Priority, const CORE: CoreId, T: StorageGroupMember<PRIO, CORE>>
    SharedStorageProvider<PRIO, CORE> for T
{
}

/// A storage group with no context of its own, for handlers at
/// interrupt priority `PRIO` on core `CORE` to join. Declared as a
/// `static` and passed by reference to a builder's `share_storage_with`.
///
/// ```ignore
/// static IO: StorageGroup<{ Priority::interrupt(1) }> = StorageGroup::new();
///
/// let executor = EXECUTOR.init().share_storage_with(&IO).publish().build();
/// let exti0 = EXTI0.init(irq).share_storage_with(&IO).attach(|| { .. });
/// ```
pub struct StorageGroup<const PRIO: Priority, const CORE: CoreId = { CoreId::DEFAULT }> {
    storage: LocalStorage,
}

impl<const PRIO: Priority, const CORE: CoreId> StorageGroup<PRIO, CORE> {
    /// Fails compilation where evaluated for a `PRIO` other than an
    /// interrupt priority.
    const PRIO_IS_INTERRUPT: () = assert!(
        PRIO.is_interrupt(),
        "Storage group priority must be an interrupt priority"
    );

    /// `PRIO` must be an interrupt priority; any other fails to compile.
    pub const fn new() -> Self {
        let () = Self::PRIO_IS_INTERRUPT;
        Self {
            storage: LocalStorage::new(),
        }
    }
}

/// `StorageGroup::new` rejects a thread priority.
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::Priority;
/// use scars::local::StorageGroup;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = StorageGroup::<{ Priority::thread(1) }>::new();
/// }
/// ```
#[cfg(doctest)]
struct NewRejectsPrio;

// SAFETY: the storage is reached only by the group's members, which run
// mutually exclusively at `PRIO` on `CORE`, and by `share_with` during
// `init`.
unsafe impl<const PRIO: Priority, const CORE: CoreId> Sync for StorageGroup<PRIO, CORE> {}

// SAFETY: the group is typed by `PRIO` and `CORE`; every builder that
// joins it carries the same parameters.
unsafe impl<const PRIO: Priority, const CORE: CoreId> StorageGroupMember<PRIO, CORE>
    for &'static StorageGroup<PRIO, CORE>
{
    fn shared_storage(&self) -> SharedStorage<PRIO, CORE> {
        SharedStorage::from_storage(&self.storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Static-dispatch surface, exercised against the test thread's
    // own local storage.

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct AU1(u32);
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct AU2(u64);
    #[derive(Debug, PartialEq, Eq)]
    struct AU3(u32);
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct AU4(u32);
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct AU5(u64);

    static AU1_CELL: ConstLocalCell<AU1> = ConstLocalCell::new(AU1(1));
    static AU2_CELL: ConstLocalCell<AU2> = ConstLocalCell::new(AU2(2));
    static AU3_CELL: ConstLocalCell<AU3> = ConstLocalCell::new(AU3(3));
    static AU4_CELL: LocalCell<AU4> = LocalCell::new();
    static AU5_CELL: LocalCell<AU5> = LocalCell::new();

    #[test_case]
    fn audit_local_storage_static_dispatch_methods() {
        LocalStorage::put_take::<AU1>(&AU1_CELL);
        LocalStorage::put::<AU2>(AU2_CELL.take());
        LocalStorage::put_take::<AU3>(&AU3_CELL);
        LocalStorage::put_init::<AU4>(&AU4_CELL, AU4(4));
        LocalStorage::put_init_with::<AU5>(&AU5_CELL, || AU5(5));

        assert!(LocalStorage::contains::<AU1>());
        assert_eq!(LocalStorage::get::<AU1>(), Some(AU1(1)));
        assert!(LocalStorage::as_ptr::<AU1>().is_some());

        LocalStorage::set::<AU1>(AU1(11)).unwrap();
        assert_eq!(LocalStorage::replace::<AU1>(AU1(111)), Ok(AU1(11)));

        LocalStorage::with::<AU1, _>(|v| assert_eq!(*v, AU1(111)));
        LocalStorage::with::<AU3, _>(|v| assert_eq!(*v, AU3(3)));
        LocalStorage::with_mut::<AU2, _>(|v| v.0 = 22);
        LocalStorage::with_mut::<AU3, _>(|v| v.0 = 33);

        let h = LocalStorage::remove::<AU4>().unwrap();
        LocalStorage::put::<AU4>(h);
        assert!(LocalStorage::contains::<AU4>());

        {
            let r = LocalStorage::borrow::<AU1>().unwrap();
            assert_eq!(*r, AU1(111));
        }
        {
            let mut r = LocalStorage::borrow_mut::<AU2>().unwrap();
            r.0 = 222;
        }

        #[derive(Copy, Clone, Debug, PartialEq, Eq)]
        struct AUMissing(u8);
        assert!(!LocalStorage::contains::<AUMissing>());
        assert!(LocalStorage::as_ptr::<AUMissing>().is_none());
        assert!(LocalStorage::get::<AUMissing>().is_none());
        assert!(LocalStorage::set::<AUMissing>(AUMissing(0)).is_err());
        assert!(LocalStorage::replace::<AUMissing>(AUMissing(0)).is_err());
        assert!(LocalStorage::with::<AUMissing, _>(|_| ()).is_none());
        assert!(LocalStorage::with_mut::<AUMissing, _>(|_| ()).is_none());
        assert!(LocalStorage::borrow::<AUMissing>().is_none());
        assert!(LocalStorage::borrow_mut::<AUMissing>().is_none());
        assert!(LocalStorage::remove::<AUMissing>().is_none());
    }

    // Storage groups, exercised on `StorageGroup` statics so no handler
    // is involved.

    const PRIO: Priority = Priority::interrupt(1);

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct GA(u32);
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct GB(u32);
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct GC(u32);

    #[test_case]
    fn joining_merges_the_entries_of_both_groups() {
        static A: StorageGroup<PRIO> = StorageGroup::new();
        static B: StorageGroup<PRIO> = StorageGroup::new();
        static A_CELL: ConstLocalCell<GA> = ConstLocalCell::new(GA(1));
        static B_CELL: ConstLocalCell<GB> = ConstLocalCell::new(GB(2));

        A.storage.head().put_take(&A_CELL);
        B.storage.head().put_take(&B_CELL);
        A.storage.share_with(&B.storage);

        for storage in [&A.storage, &B.storage] {
            assert_eq!(storage.head().get::<GA>(), Some(GA(1)));
            assert_eq!(storage.head().get::<GB>(), Some(GB(2)));
        }
        assert!(core::ptr::eq(A.storage.head(), B.storage.head()));
    }

    #[test_case]
    fn a_root_that_joins_later_brings_its_members() {
        static A: StorageGroup<PRIO> = StorageGroup::new();
        static B: StorageGroup<PRIO> = StorageGroup::new();
        static C: StorageGroup<PRIO> = StorageGroup::new();
        static A_CELL: ConstLocalCell<GA> = ConstLocalCell::new(GA(1));
        static B_CELL: ConstLocalCell<GB> = ConstLocalCell::new(GB(2));
        static C_CELL: ConstLocalCell<GC> = ConstLocalCell::new(GC(3));

        // B joins A, then A joins C: B resolves through A to C.
        B.storage.share_with(&A.storage);
        B.storage.head().put_take(&B_CELL);
        A.storage.head().put_take(&A_CELL);
        A.storage.share_with(&C.storage);
        C.storage.head().put_take(&C_CELL);

        for storage in [&A.storage, &B.storage, &C.storage] {
            assert!(core::ptr::eq(storage.head(), &C.storage.owned));
            assert_eq!(storage.head().get::<GA>(), Some(GA(1)));
            assert_eq!(storage.head().get::<GB>(), Some(GB(2)));
            assert_eq!(storage.head().get::<GC>(), Some(GC(3)));
        }

        // A later put through any member lands in the one list.
        assert_eq!(B.storage.head().set::<GC>(GC(30)), Ok(()));
        assert_eq!(C.storage.head().get::<GC>(), Some(GC(30)));
        assert!(A.storage.head().remove::<GB>().is_some());
        assert!(!C.storage.head().contains::<GB>());
    }

    #[test_case]
    fn joining_the_same_group_again_is_a_no_op() {
        static A: StorageGroup<PRIO> = StorageGroup::new();
        static B: StorageGroup<PRIO> = StorageGroup::new();
        static A_CELL: ConstLocalCell<GA> = ConstLocalCell::new(GA(1));

        A.storage.head().put_take(&A_CELL);
        A.storage.share_with(&B.storage);
        A.storage.share_with(&B.storage);
        B.storage.share_with(&A.storage);

        assert!(core::ptr::eq(A.storage.head(), &B.storage.owned));
        assert_eq!(B.storage.head().get::<GA>(), Some(GA(1)));
        assert!(B.storage.redirect.load(Ordering::Relaxed).is_null());
    }

    #[test_case]
    fn a_borrowed_entry_moves_with_the_merge() {
        static A: StorageGroup<PRIO> = StorageGroup::new();
        static B: StorageGroup<PRIO> = StorageGroup::new();
        static A_CELL: ConstLocalCell<GA> = ConstLocalCell::new(GA(1));

        A.storage.head().put_take(&A_CELL);
        let guard = A.storage.head().borrow::<GA>().unwrap();
        A.storage.share_with(&B.storage);

        assert_eq!(*guard, GA(1));
        assert_eq!(B.storage.head().get::<GA>(), Some(GA(1)));
        drop(guard);
        assert_eq!(B.storage.head().with_mut::<GA, _>(|v| v.0 = 11), Some(()));
        assert_eq!(A.storage.head().get::<GA>(), Some(GA(11)));
    }
}
