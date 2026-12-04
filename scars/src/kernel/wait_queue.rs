use crate::Priority;
use crate::kernel::list::{LinkedList, LinkedListTag, Node, impl_linked};
use crate::priority::AtomicPriority;
use crate::sync::CorePreemptLockKey;
use crate::sync::atomic::Ordering;
use core::pin::Pin;
use core::ptr::NonNull;

pub struct WaitQueueTag {}

impl LinkedListTag for WaitQueueTag {}

pub struct WaitQueueEntry {
    /// Link for the WaitQueue.
    pub(crate) wait_queue_link: Node<Self, WaitQueueTag>,

    /// Priority this entry is ordered by, written at insert and
    /// reinsert. Stored rather than read back through the owner so the
    /// ordering scan needs no lock key: a task's priority is its
    /// executor's and never moves, and a thread's changes only on
    /// paths that already reinsert (priority inheritance).
    priority: AtomicPriority,

    on_resume: fn(*const ()),
    arg: *const (),
}

impl WaitQueueEntry {
    pub const fn new() -> WaitQueueEntry {
        WaitQueueEntry {
            wait_queue_link: Node::new(),
            priority: AtomicPriority::new(Priority::MIN),
            on_resume: |_| {},
            arg: core::ptr::null(),
        }
    }

    /// Wire `owner` as the receiver of the on-resume callback. The
    /// generic trampoline is monomorphized per `H`.
    ///
    /// # Safety
    /// `owner` must point to an `H` that stays valid for as long as the
    /// entry can be notified.
    pub unsafe fn init_for<H: WaitQueueEntryHandler>(&mut self, owner: *const H) {
        self.on_resume = waiter_trampoline::<H>;
        self.arg = owner as *const ();
    }

    pub fn notify(&self) {
        (self.on_resume)(self.arg);
    }

    /// Priority this entry is currently ordered by.
    pub fn priority(&self) -> Priority {
        self.priority.load(Ordering::Relaxed)
    }

    fn set_priority(&self, priority: Priority) {
        self.priority.store(priority, Ordering::Relaxed);
    }
}

impl_linked!(wait_queue_link, WaitQueueEntry, WaitQueueTag);

/// Owner of a [`WaitQueueEntry`]. Implemented by types whose entries
/// participate in a wait queue and need to be notified when removed
/// (resumed). Mirrors
/// [`KernelTimerHandler`](crate::kernel::scheduler::KernelTimerHandler)
/// and [`PendingWorkHandler`](crate::kernel::scheduler::PendingWorkHandler).
pub trait WaitQueueEntryHandler: Sized + 'static {
    fn on_resume(this: &'static Self);
}

fn waiter_trampoline<H: WaitQueueEntryHandler>(arg: *const ()) {
    let this: &'static H = unsafe { &*(arg as *const H) };
    H::on_resume(this);
}

/// A [`WaitQueue`] behind the lock of its owner. The wake paths of a
/// blocked thread reach the queue it waits on through a
/// [`WaitQueueHandle`], without naming the lock's type, and take the
/// lock under the kernel admission rule of
/// [`NestingLock::kernel_try_with`](crate::sync::NestingLock::kernel_try_with).
pub(crate) trait LockedWaitQueue {
    /// Remove `entry` from the queue. `Ok(true)` if this call unlinked
    /// the entry, `Ok(false)` if it was no longer queued (a notifier
    /// already popped it), `Err(())` if the queue's lock could not be
    /// taken from this context.
    fn try_remove(
        self: Pin<&Self>,
        pkey: CorePreemptLockKey<'_>,
        entry: Pin<&WaitQueueEntry>,
    ) -> Result<bool, ()>;

    /// Move `entry` to `priority` in the queue. `Ok(())` also when the
    /// entry is no longer queued, `Err(())` if the queue's lock could
    /// not be taken from this context.
    fn try_reinsert(
        self: Pin<&Self>,
        priority: Priority,
        entry: Pin<&WaitQueueEntry>,
    ) -> Result<(), ()>;
}

/// The wait queue a thread is armed on, which the thread's wake paths
/// reach through [`LockedWaitQueue`].
#[derive(Clone, Copy)]
pub(crate) struct WaitQueueHandle(NonNull<dyn LockedWaitQueue>);

impl WaitQueueHandle {
    /// A handle to `queue`.
    ///
    /// # Safety
    /// `queue` stays alive at its pinned address for as long as the
    /// handle is used.
    pub unsafe fn new(queue: Pin<&(dyn LockedWaitQueue + 'static)>) -> Self {
        WaitQueueHandle(NonNull::from(queue.get_ref()))
    }

    /// [`LockedWaitQueue::try_remove`] on the queue.
    ///
    /// # Safety
    /// The queue is alive: the contract of [`new`](Self::new) holds.
    pub unsafe fn try_remove(
        &self,
        pkey: CorePreemptLockKey<'_>,
        entry: Pin<&WaitQueueEntry>,
    ) -> Result<bool, ()> {
        // SAFETY: `new` took the queue pinned, and the caller keeps it
        // alive.
        unsafe { Pin::new_unchecked(self.0.as_ref()) }.try_remove(pkey, entry)
    }

    /// [`LockedWaitQueue::try_reinsert`] on the queue.
    ///
    /// # Safety
    /// As for [`try_remove`](Self::try_remove).
    pub unsafe fn try_reinsert(
        &self,
        priority: Priority,
        entry: Pin<&WaitQueueEntry>,
    ) -> Result<(), ()> {
        // SAFETY: as in `try_remove`.
        unsafe { Pin::new_unchecked(self.0.as_ref()) }.try_reinsert(priority, entry)
    }
}

/// Priority-ordered wait queue of [`WaitQueueEntry`] without an owning
/// lock. Intended to live inside a
/// [`PinProtected`](crate::sync::PinProtected) `T` field; mutual
/// exclusion is provided by the enclosing `PinProtected::with`.
/// All entries are pinned (they hold intrusive
/// pointers), so all mutating methods take `Pin<&mut Self>`.
///
/// An entry's owner unlinks it under the queue's lock before the entry's
/// storage ends: a thread's entry lives in its `'static` `RawThread`, a
/// task's in the `AsyncWaiter` whose drop releases it under `L`.
pub struct WaitQueue {
    list: LinkedList<WaitQueueEntry, WaitQueueTag>,
}

/// Code outside the crate names neither `WaitQueue` nor `WaitQueueEntry`.
///
/// ```compile_fail,E0603
/// #![no_std]
///
/// use scars::kernel::wait_queue::{WaitQueue, WaitQueueEntry};
/// ```
#[cfg(doctest)]
struct WaitQueueCrateOnly;

impl WaitQueue {
    pub const fn new() -> WaitQueue {
        WaitQueue {
            list: LinkedList::new(),
        }
    }

    pub fn is_empty(self: Pin<&Self>) -> bool {
        let list = unsafe { self.map_unchecked(|s| &s.list) };
        list.is_empty()
    }

    /// Insert `entry` in priority order. Higher-priority entries come
    /// first; ties insert after existing same-priority entries (FIFO
    /// within a priority).
    #[inline(never)]
    pub fn push_priority(self: Pin<&mut Self>, priority: Priority, entry: Pin<&WaitQueueEntry>) {
        entry.set_priority(priority);
        let list = unsafe { self.map_unchecked_mut(|s| &mut s.list) };
        list.insert_after(entry, |s| s.priority() >= priority);
    }

    #[inline(never)]
    pub fn pop_front<'item>(self: Pin<&mut Self>) -> Option<Pin<&'item WaitQueueEntry>> {
        let list = unsafe { self.map_unchecked_mut(|s| &mut s.list) };
        list.pop_front()
    }

    #[inline(never)]
    pub fn remove(self: Pin<&mut Self>, entry: Pin<&WaitQueueEntry>) {
        let list = unsafe { self.map_unchecked_mut(|s| &mut s.list) };
        list.remove(entry);
    }

    /// Remove `entry` (assumed currently in the list) and re-insert at
    /// `priority`. Used by the priority-inheritance reinsert path when
    /// a waiter's priority changes.
    #[inline(never)]
    pub fn reinsert(self: Pin<&mut Self>, priority: Priority, entry: Pin<&WaitQueueEntry>) {
        entry.set_priority(priority);
        let mut list = unsafe { self.map_unchecked_mut(|s| &mut s.list) };
        list.as_mut().remove(entry);
        list.insert_after(entry, |s| s.priority() >= priority);
    }
}
