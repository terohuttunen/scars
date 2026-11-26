use crate::Priority;
use crate::cell::{LockedPinRefCell, PinRefCell};
use crate::events::raw::RawEventHandler;
use crate::in_interrupt;
use crate::kernel::atomic_queue::{AtomicNode, impl_atomic_linked};
use crate::kernel::list::{LinkedList, LinkedListNode, LinkedListTag, Node, impl_linked};
use crate::kernel::scheduler::{ExecStateTag, ExecutionContext, Scheduler};
use crate::priority::AtomicPriority;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::sync::lock::preempt_lock::PreemptLockKey;
use crate::sync::{CorePreemptLock, CorePreemptLockKey, NestingLock, PreemptLock};
use crate::task::raw_task::RawTask;
use crate::thread::RawThread;
use crate::time::Instant;
use core::cell::Cell;
use core::future::{Future, poll_fn};
use core::pin::{Pin, pin};
use core::task::{RawWaker, Waker};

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

#[derive(Clone, Copy)]
pub(crate) struct WaitQueueHandle {
    queue: *const (),
    vtable: &'static WaitQueueVTable,
}

#[allow(dead_code)]
impl WaitQueueHandle {
    /// Remove `entry` from the wait queue. `Ok(true)` if this
    /// call unlinked the entry, `Ok(false)` if it was no longer
    /// queued (a notifier already popped it), `Err(())` if the
    /// queue's lock could not be taken from this context.
    pub unsafe fn try_remove(
        &self,
        pkey: CorePreemptLockKey<'_>,
        entry: Pin<&WaitQueueEntry>,
    ) -> Result<bool, ()> {
        unsafe { (self.vtable.try_remove)(self.queue, pkey, entry.get_ref()) }
    }

    pub unsafe fn try_reinsert(
        &self,
        priority: Priority,
        entry: Pin<&WaitQueueEntry>,
    ) -> Result<(), ()> {
        unsafe { (self.vtable.try_reinsert)(self.queue, priority, entry.get_ref()) }
    }

    pub fn to_raw(&self) -> (*const (), *const WaitQueueVTable) {
        (self.queue, self.vtable)
    }

    pub unsafe fn from_raw(queue: *const (), vtable: *const WaitQueueVTable) -> Self {
        Self {
            queue,
            vtable: unsafe { &*(vtable as *const WaitQueueVTable) },
        }
    }
}

#[allow(dead_code)]
pub(crate) struct WaitQueueVTable {
    pub(crate) try_remove:
        unsafe fn(*const (), CorePreemptLockKey<'_>, *const WaitQueueEntry) -> Result<bool, ()>,
    pub(crate) try_reinsert:
        unsafe fn(*const (), Priority, *const WaitQueueEntry) -> Result<(), ()>,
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
