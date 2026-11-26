//! Deferred-work queue: operations on kernel objects posted from any
//! context or core and completed by the owning core's service call
//! under its preempt lock.
//!
//! An entry is an intrusive node in its owner (a thread, an event
//! timer) with a mask of pending operation bits and a completion
//! callback fixed at construction. Posting ORs the bits into the mask
//! and links the entry; an entry already linked accumulates bits. The
//! drain pops each entry, takes its mask, and calls the callback with
//! the bits; a callback that cannot complete a bit re-ORs it and
//! returns `false`, and the drain re-queues the entry for a retry on
//! the next drain. Queue and mask are atomic: a post and the drain
//! interleave without loss. The callback runs on the owning core with
//! its key.
//!
//! The queue is MPSC: any context or core posts, one drain per core
//! consumes, pending posts signalled through `work_pending` and
//! retries through `deferred`.

use crate::kernel::atomic_queue::{AtomicNode, AtomicQueue, impl_atomic_linked};
use crate::kernel::scheduler::ExecStateTag;
use crate::kernel::scheduler::RawScheduler;
use crate::sync::CorePreemptLockKey;
use crate::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use core::marker::PhantomData;
use core::pin::Pin;

pub type WorkQueue = AtomicWorkQueue;
/// The queue link of a [`RawPendingWorkEntry`].
pub type WorkQueueNode = AtomicNode<RawPendingWorkEntry, ExecStateTag>;

/// Type-erased completion callback stored in [`RawPendingWorkEntry`].
/// The first argument is the receiver published via
/// [`RawPendingWorkEntry::set_receiver`]; the last is the operation
/// bits to complete. `true` when every bit is complete.
pub type RawPendingWorkCallback =
    fn(*const (), CorePreemptLockKey<'_>, Pin<&mut RawScheduler>, u32) -> bool;

/// Type-erased deferred-work entry, embedded in its owner.
pub struct RawPendingWorkEntry {
    pub(crate) node: WorkQueueNode,

    /// Operation bits posted and not yet completed. ORed by
    /// [`Self::set_pending`] from any context, taken by the drain with a
    /// `swap`; the bits' meaning belongs to `complete_fn`.
    pub(crate) pending_mask: AtomicU32,

    /// Completion callback, fixed at construction.
    complete_fn: RawPendingWorkCallback,
    /// The owner, passed to `complete_fn`. Published by
    /// [`Self::set_receiver`] with `Release` and read by [`Self::complete`]
    /// with `Acquire`, so the callback observes the owner's
    /// initialization. `null` skips the dispatch.
    receiver: AtomicPtr<()>,
}

impl RawPendingWorkEntry {
    /// Construct an unlinked entry with no receiver.
    pub const fn new(complete_fn: RawPendingWorkCallback) -> Self {
        Self {
            node: WorkQueueNode::new(),
            pending_mask: AtomicU32::new(0),
            complete_fn,
            receiver: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    /// Publish `receiver` as the owner. Any context; idempotent.
    pub fn set_receiver(&self, receiver: *const ()) {
        self.receiver.store(receiver as *mut (), Ordering::Release);
    }

    /// Complete `ops` through the callback. `true` when every bit is
    /// complete, or when no receiver is published.
    pub fn complete(
        &self,
        pkey: CorePreemptLockKey<'_>,
        scheduler: Pin<&mut RawScheduler>,
        ops: u32,
    ) -> bool {
        let receiver = self.receiver.load(Ordering::Acquire);
        if receiver.is_null() {
            true
        } else {
            (self.complete_fn)(receiver as *const (), pkey, scheduler, ops)
        }
    }

    /// OR `mask` into the pending bits. Any context. `Relaxed`: the
    /// drain's read-modify-write reads the latest value in the mask's
    /// modification order, and the bits carry no payload.
    pub fn set_pending(&self, mask: u32) {
        self.pending_mask.fetch_or(mask, Ordering::Relaxed);
    }
}

impl_atomic_linked!(node, RawPendingWorkEntry, ExecStateTag);

/// Compile-time binding of a receiver type `Self` to a
/// [`PendingWorkEntry<Self>`]'s completion callback.
///
/// `complete` receives `Pin<&'static Self>`: queue entries are intrusive
/// nodes that the scheduler may dispatch arbitrarily later than the
/// publishing call, so the receiver must outlive any queue membership.
///
/// The return value tells the drain whether the entry is done. `true`
/// means every dispatched op bit was handled; `false` means at least
/// one op could not be completed and the handler has re-OR'd those
/// bits into `pending_mask`.
pub trait PendingWorkHandler: Sized + 'static {
    fn complete(
        this: Pin<&'static Self>,
        pkey: CorePreemptLockKey<'_>,
        sched: Pin<&mut RawScheduler>,
        ops: u32,
    ) -> bool;
}

/// Typed wrapper over [`RawPendingWorkEntry`] parameterized by a
/// [`PendingWorkHandler`] impl.
#[repr(transparent)]
pub struct PendingWorkEntry<H: PendingWorkHandler> {
    raw: RawPendingWorkEntry,
    _phantom: PhantomData<fn() -> H>,
}

/// Monomorphized adapter from [`RawPendingWorkCallback`] to
/// [`PendingWorkHandler::complete`].
fn pending_work_trampoline<H: PendingWorkHandler>(
    receiver: *const (),
    pkey: CorePreemptLockKey<'_>,
    sched: Pin<&mut RawScheduler>,
    ops: u32,
) -> bool {
    // SAFETY: `receiver` was published by `PendingWorkEntry::<H>::set_receiver`,
    // which only accepts `Pin<&'static H>`.
    let this: Pin<&'static H> = unsafe { Pin::new_unchecked(&*(receiver as *const H)) };
    H::complete(this, pkey, sched, ops)
}

impl<H: PendingWorkHandler> PendingWorkEntry<H> {
    /// Construct an unlinked entry with no receiver.
    pub const fn new() -> Self {
        Self {
            raw: RawPendingWorkEntry::new(pending_work_trampoline::<H>),
            _phantom: PhantomData,
        }
    }

    /// Publish `owner` as the receiver. Any context; idempotent.
    pub fn set_receiver(&self, owner: Pin<&'static H>) {
        self.raw
            .set_receiver(owner.get_ref() as *const _ as *const ());
    }

    #[allow(dead_code)]
    pub fn set_pending(&self, mask: u32) {
        self.raw.set_pending(mask)
    }

    #[allow(dead_code)]
    pub fn complete(
        &self,
        pkey: CorePreemptLockKey<'_>,
        scheduler: Pin<&mut RawScheduler>,
        ops: u32,
    ) -> bool {
        self.raw.complete(pkey, scheduler, ops)
    }

    /// Project to the raw entry for queue operations.
    pub fn raw(self: Pin<&Self>) -> Pin<&RawPendingWorkEntry> {
        // SAFETY: structural pin projection; `raw` never moves out of the
        // pinned entry.
        unsafe { self.map_unchecked(|t| &t.raw) }
    }
}

/// One core's deferred-work queue.
pub struct AtomicWorkQueue {
    /// A post has been made since the last drain. Stored `Release` by
    /// `queue_work` after the push and taken `AcqRel` by the drain's
    /// loop condition, so the drain observes the pushed entry; a post
    /// that lands during a drain re-runs the loop. Read by the
    /// preempt-lock release, which pends the drain.
    work_pending: AtomicBool,
    /// A drain re-queued an entry whose wait queue a preempted thread
    /// holds. Stored `Release` by the drain and taken `AcqRel` by the
    /// next one. Read by
    /// [`Scheduler::retry_deferred_work`](crate::kernel::scheduler::Scheduler::retry_deferred_work)
    /// on that thread's release, not by the preempt-lock release.
    deferred: AtomicBool,
    queue: AtomicQueue<RawPendingWorkEntry, ExecStateTag>,
}

impl AtomicWorkQueue {
    pub fn new() -> Self {
        Self {
            work_pending: AtomicBool::new(false),
            deferred: AtomicBool::new(false),
            queue: AtomicQueue::new(),
        }
    }

    /// Post `work` for `pending_work`: OR the bits, link the entry when
    /// it is unlinked, and signal the drain. Any context, any core.
    pub fn queue_work(&'static self, pending_work: Pin<&RawPendingWorkEntry>, work: u32) {
        pending_work.set_pending(work);
        let _ = self.queue.try_push_back(pending_work);
        // Set for every post: a post during a drain re-runs its loop. A
        // re-queue from inside `complete_work` pushes directly and leaves
        // the flag clear.
        self.work_pending.store(true, Ordering::Release);
    }

    /// Drain: complete every queued entry's bits, re-queueing the
    /// entries whose callback reports a bit it cannot complete. Runs in
    /// the service call under the preempt lock. Bounded by the queued
    /// entries plus the posts made during the drain: a pass ends when
    /// it pops a re-queued entry again, and the loop re-runs only for a
    /// post made from outside.
    pub fn complete_work(
        &'static self,
        pkey: CorePreemptLockKey<'_>,
        mut raw_scheduler: Pin<&mut RawScheduler>,
    ) {
        let mut any_deferred = false;
        // This drain retries the entries the previous one re-queued and
        // marks them again when they defer again.
        let mut retry_deferred = self.deferred.swap(false, Ordering::AcqRel);
        while retry_deferred || self.work_pending.swap(false, Ordering::AcqRel) {
            retry_deferred = false;
            // The first entry re-queued in this pass. Popping it again
            // means every entry queued at its deferral has been visited.
            let mut first_deferred: Option<*const RawPendingWorkEntry> = None;
            while let Some(pending) = self.queue.pop_front() {
                if Some(pending.get_ref() as *const _) == first_deferred {
                    let _ = self.queue.try_push_back(pending);
                    any_deferred = true;
                    break;
                }
                // `Relaxed`: a read-modify-write reads the latest value in
                // the mask's modification order, and the bits carry no
                // payload.
                let ops = pending.pending_mask.swap(0, Ordering::Relaxed);
                let completed = pending.as_ref().complete(pkey, raw_scheduler.as_mut(), ops);
                if !completed {
                    let _ = self.queue.try_push_back(pending);
                    if first_deferred.is_none() {
                        first_deferred = Some(pending.get_ref() as *const _);
                    }
                }
            }
            // A pass whose only re-queued entry was its last pop leaves
            // the inner loop with the queue empty.
            if first_deferred.is_some() {
                any_deferred = true;
            }
        }
        if any_deferred {
            self.deferred.store(true, Ordering::Release);
        }
    }

    /// A post has been made since the last drain.
    pub fn work_pending(&'static self) -> bool {
        self.work_pending.load(Ordering::Acquire)
    }

    /// A drain re-queued an entry behind a held wait queue.
    pub fn has_deferred(&'static self) -> bool {
        self.deferred.load(Ordering::Acquire)
    }

    /// Whether a drain has an entry to complete or retry.
    pub fn has_work(&'static self) -> bool {
        self.work_pending() || self.has_deferred()
    }
}
