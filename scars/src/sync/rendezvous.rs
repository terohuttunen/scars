//! Rendezvous-style synchronization: a synchronized remote procedure
//! call between two parties, each a thread or an async task.
//!
//! A rendezvous splits into two halves via
//! [`split`](LockedRendezvous::split). The caller side
//! ([`LockedEntry`]) hands an argument to the callee side and waits
//! until the callee returns a value. The callee side ([`LockedAccept`])
//! waits until an argument arrives, runs a closure on it, and stores
//! the closure's return value for the caller side to pick up. Each
//! side has a blocking operation for a thread (`entry`, `accept`) and
//! an async operation for a task (`async_entry`, `async_accept`, and
//! `async_accept_with` for a service that awaits); any pairing works.
//!
//! Each half is a capability for one party at a time: every operation
//! takes `&mut self`, and a half moves into the thread or task that
//! uses it. Each direction has its own wait queue, so a wake reaches
//! the side it is meant for. The call passes through one slot:
//! `Empty -> Called -> Accepted -> Returned -> Empty`. Dropping an
//! `async_entry` future mid-call withdraws a call the callee has not
//! taken, and marks a taken one abandoned so the callee's result is
//! discarded; the slot then returns to `Empty` and the next call
//! waits for it.
//!
//! The blocking operations run in thread context only and block
//! without bound; `Notify::arm` raises
//! `RuntimeError::NotInThread` from an interrupt
//! handler. The async operations run on any SCARS executor. Every
//! operation acquires `L` in the context it runs in, which bounds the
//! choice of `L` by the contexts of the two sides. A task on a thread
//! executor is thread context.
//!
//! | `L`                                          | thread side | event-handler-executor side |
//! | -------------------------------------------- | ----------- | --------------------------- |
//! | [`PreemptLock`] ([`Rendezvous`])         | yes         | no                          |
//! | [`CeilingLock`], thread ceiling          | yes         | no                          |
//! | [`CeilingLock`], interrupt ceiling       | yes         | ceiling >= executor priority |
//! | [`InterruptLock`](crate::sync::InterruptLock) | yes | yes                     |
//!
//! [`CeilingRendezvous`] names the ceiling-locked form.
//!
//! A rendezvous is a `static`. [`split`](LockedRendezvous::split)
//! claims it and returns the `(LockedEntry, LockedAccept)` pair; a
//! second `split` panics, so each side has one party.
//!
//! ```ignore
//! use scars::prelude::*;
//! use scars::sync::rendezvous::CeilingRendezvous;
//!
//! static RV: CeilingRendezvous<u32, u32, { Priority::thread(3) }> = CeilingRendezvous::new();
//!
//! let (mut entry, mut accept) = RV.split();
//!
//! // The caller's thread:
//! CALLER.init(CALLER_STACK.init()).attach(move || {
//!     let result: u32 = entry.entry(21);
//!     scars::println!("result {}", result);
//!     loop { scars::delay(Duration::from_secs(1)); }
//! }).start();
//!
//! // The callee's thread:
//! ACCEPTOR.init(ACCEPTOR_STACK.init()).attach(move || loop {
//!     accept.accept(|arg: u32| arg * 2);
//! }).start();
//! ```

use crate::Priority;
use crate::fault::{KernelPanic, kernel_panic};
use crate::kernel::hal::CoreId;
use crate::sync::{BarrierResult, CeilingLock, NestingLock, Notify, PreemptLock, Protected};
use static_cell::ConstStaticCell;

pub type CeilingRendezvous<
    A,
    R,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedRendezvous<A, R, CeilingLock<CEILING, CORE>>;

pub type Rendezvous<A, R, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedRendezvous<A, R, PreemptLock<CORE>>;

/// The call slot. Under `L`. Transitions: `Empty -> Called` by the
/// caller's deposit; `Called -> Accepted` by the callee taking the
/// argument; `Accepted -> Returned` by the callee's deposit;
/// `Returned -> Empty` by the caller's pickup. A dropped `async_entry`
/// moves `Called -> Empty` and `Returned -> Empty`, and `Accepted ->
/// Abandoned`; the callee's deposit then moves `Abandoned -> Empty`.
enum Slot<A, R> {
    Empty,
    Called(A),
    Accepted,
    Returned(R),
    #[cfg(feature = "async")]
    Abandoned,
}

/// Two-party RPC channel parameterised over a single nesting-lock `L`,
/// claimed once by [`split`](Self::split). Use the [`Rendezvous`] /
/// [`CeilingRendezvous`] aliases for the supported configurations.
pub struct LockedRendezvous<A, R, L: NestingLock>
where
    A: Send + 'static,
    R: Send + 'static,
{
    raw: ConstStaticCell<RawRendezvous<A, R, L>>,
}

impl<A, R, L: NestingLock> LockedRendezvous<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    pub const fn new() -> LockedRendezvous<A, R, L> {
        LockedRendezvous {
            raw: ConstStaticCell::new(RawRendezvous::new()),
        }
    }

    /// Claim the rendezvous and return its caller-side and callee-side
    /// halves. Panics on a second call.
    pub fn split(&'static self) -> (LockedEntry<A, R, L>, LockedAccept<A, R, L>) {
        let rendezvous: &'static RawRendezvous<A, R, L> = self.raw.take();
        (LockedEntry { rendezvous }, LockedAccept { rendezvous })
    }
}

/// The call slot and the two wait queues, reached through the halves
/// that [`LockedRendezvous::split`] returns.
struct RawRendezvous<A, R, L: NestingLock>
where
    A: Send + 'static,
    R: Send + 'static,
{
    slot: Protected<Slot<A, R>, L>,
    /// The callee waits here for an argument; the caller notifies it
    /// after depositing one.
    called: Notify<L>,
    /// The caller waits here for a result, or for the slot to empty
    /// after an abandoned call; the callee notifies it after every
    /// deposit.
    returned: Notify<L>,
}

// SAFETY: `RawRendezvous` is private to this module and built only by
// `LockedRendezvous::new`, inside the cell; it moves only as that
// unclaimed value, whose wait queues hold no entry: a waiter links only
// through the halves `split` returns, which reach the rendezvous by
// `&'static` and never move it. The slot holds `A` and `R`, both `Send`.
unsafe impl<A, R, L: NestingLock> Send for RawRendezvous<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
}

impl<A, R, L: NestingLock> RawRendezvous<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    const fn new() -> RawRendezvous<A, R, L> {
        RawRendezvous {
            slot: Protected::new(Slot::Empty),
            called: Notify::new(),
            returned: Notify::new(),
        }
    }

    /// The callee's deposit: `Accepted -> Returned`, or `Abandoned ->
    /// Empty` with the result dropped. Wakes the caller either way,
    /// since it may be waiting for the slot to empty.
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn deposit_result(&'static self, result: R) {
        self.slot.with(|_, slot| match slot {
            Slot::Accepted => *slot = Slot::Returned(result),
            #[cfg(feature = "async")]
            Slot::Abandoned => *slot = Slot::Empty,
            _ => kernel_panic(&KernelPanic::RendezvousState),
        });
        self.returned.notify_one();
    }
}

impl<A, R> Slot<A, R> {
    /// `Called -> Accepted`, handing out the argument; `None` when no
    /// call is pending.
    fn take_call(&mut self) -> Option<A> {
        match core::mem::replace(self, Slot::Accepted) {
            Slot::Called(arg) => Some(arg),
            other => {
                *self = other;
                None
            }
        }
    }

    /// `Returned -> Empty`, handing out the result; `None` while the
    /// callee has not returned.
    fn take_result(&mut self) -> Option<R> {
        match core::mem::replace(self, Slot::Empty) {
            Slot::Returned(result) => Some(result),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// Caller-side handle of a rendezvous. Hand the argument to
/// [`entry`](Self::entry) or [`async_entry`](Self::async_entry) and
/// wait until the callee returns a value. One caller at a time: both
/// take `&mut self`.
pub struct LockedEntry<A, R, L: NestingLock + 'static>
where
    A: Send + 'static,
    R: Send + 'static,
{
    rendezvous: &'static RawRendezvous<A, R, L>,
}

impl<A, R, L: NestingLock + 'static> LockedEntry<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    /// Hands `arg` to the callee side and blocks until it stores a
    /// result. Thread context only; blocks until the slot is free of a
    /// previous abandoned call and then until the callee's `accept`
    /// returns, without bound. The lock `L` is held only around the
    /// deposit and the pickup.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn entry(&mut self, arg: A) -> R {
        let rendezvous = self.rendezvous;
        // Deposit the argument once the slot is empty, then wake the
        // accept side.
        let mut arg = Some(arg);
        rendezvous.slot.with_barrier(|key, slot| match slot {
            // `arg` holds the argument until this deposit ends the barrier.
            Slot::Empty => {
                if let Some(arg) = arg.take() {
                    *slot = Slot::Called(arg);
                }
                BarrierResult::Done(())
            }
            _ => BarrierResult::Wait(rendezvous.returned.arm(key)),
        });
        rendezvous.called.notify_one();

        // Wait for the result. The check runs under `L` before arming,
        // so a result deposited between the notify and the arm is found
        // on the first pass.
        rendezvous
            .slot
            .with_barrier(|key, slot| match slot.take_result() {
                Some(result) => BarrierResult::Done(result),
                None => BarrierResult::Wait(rendezvous.returned.arm(key)),
            })
    }

    /// [`entry`](Self::entry) for a task: waits on the task's executor
    /// instead of blocking. Dropping the future before it completes
    /// withdraws the call if the callee has not taken it, or has the
    /// callee's result discarded if it has; either way the slot is
    /// empty again before the next call deposits.
    #[cfg(feature = "async")]
    pub async fn async_entry(&mut self, arg: A) -> R {
        let rendezvous = self.rendezvous;
        let mut arg = Some(arg);
        rendezvous
            .slot
            .async_with_barrier(|_, slot| match slot {
                // `arg` holds the argument until this deposit ends the
                // barrier.
                Slot::Empty => {
                    if let Some(arg) = arg.take() {
                        *slot = Slot::Called(arg);
                    }
                    BarrierResult::Done(())
                }
                _ => BarrierResult::Wait(rendezvous.returned.async_arm()),
            })
            .await;
        // Armed from here: a drop before the pickup undoes the call.
        let call = PendingCall { rendezvous };
        rendezvous.called.notify_one();

        let result = rendezvous
            .slot
            .async_with_barrier(|_, slot| match slot.take_result() {
                Some(result) => BarrierResult::Done(result),
                None => BarrierResult::Wait(rendezvous.returned.async_arm()),
            })
            .await;
        call.completed();
        result
    }
}

/// A deposited call whose result has not been picked up. Dropped
/// without `completed`, it withdraws or abandons the call.
#[cfg(feature = "async")]
struct PendingCall<A, R, L: NestingLock + 'static>
where
    A: Send + 'static,
    R: Send + 'static,
{
    rendezvous: &'static RawRendezvous<A, R, L>,
}

#[cfg(feature = "async")]
impl<A, R, L: NestingLock + 'static> PendingCall<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    /// The result is taken and the slot is `Empty`: nothing to undo.
    fn completed(self) {
        core::mem::forget(self);
    }
}

#[cfg(feature = "async")]
impl<A, R, L: NestingLock + 'static> Drop for PendingCall<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    fn drop(&mut self) {
        self.rendezvous.slot.with(|_, slot| match slot {
            // Not taken: withdrawn, the callee never sees it.
            Slot::Called(_) => *slot = Slot::Empty,
            // Taken: the callee's deposit discards its result.
            Slot::Accepted => *slot = Slot::Abandoned,
            // Returned but not picked up: dropped with the result.
            Slot::Returned(_) => *slot = Slot::Empty,
            Slot::Empty | Slot::Abandoned => {}
        });
    }
}

/// Callee-side handle of a rendezvous. Wait for an argument with
/// [`accept`](Self::accept) or [`async_accept`](Self::async_accept),
/// run a closure on it, and stash the closure's result for the caller
/// side to retrieve. One callee at a time: both take `&mut self`.
pub struct LockedAccept<A, R, L: NestingLock + 'static>
where
    A: Send + 'static,
    R: Send + 'static,
{
    rendezvous: &'static RawRendezvous<A, R, L>,
}

impl<A, R, L: NestingLock + 'static> LockedAccept<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    /// Blocks until the caller side issues an argument, runs `closure`
    /// on it, and stores the closure's return value for the caller's
    /// `entry` call to receive. Thread context only; blocks until a
    /// caller deposits an argument, without bound. `closure` runs at
    /// the callee's priority with `L` released.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn accept<F: FnOnce(A) -> R>(&mut self, closure: F) {
        let rendezvous = self.rendezvous;
        // Wait for the argument.
        let arg = rendezvous
            .slot
            .with_barrier(|key, slot| match slot.take_call() {
                Some(arg) => BarrierResult::Done(arg),
                None => BarrierResult::Wait(rendezvous.called.arm(key)),
            });

        // Compute result outside the lock.
        let result = closure(arg);

        rendezvous.deposit_result(result);
    }

    /// [`accept`](Self::accept) for a task: waits on the task's
    /// executor instead of blocking. `closure` runs in the executor's
    /// context with `L` released and must not block. Dropping the
    /// future while waiting leaves the rendezvous as it was; the
    /// closure and the deposit run without an await between them.
    #[cfg(feature = "async")]
    pub async fn async_accept<F: FnOnce(A) -> R>(&mut self, closure: F) {
        let arg = self.async_take().await;
        let result = closure(arg);
        self.rendezvous.deposit_result(result);
    }

    /// [`async_accept`](Self::async_accept) whose service is itself a
    /// future: takes the argument, awaits `service(arg)`, and deposits
    /// its output. The callee can drive other async work on the
    /// caller's behalf between the take and the reply. Dropping the
    /// future in that window raises
    /// `RuntimeError::RendezvousAbandoned`: the caller waits for a
    /// result nothing produces.
    #[cfg(feature = "async")]
    pub async fn async_accept_with<F, Fut>(&mut self, service: F)
    where
        F: FnOnce(A) -> Fut,
        Fut: core::future::Future<Output = R>,
    {
        let rendezvous = self.rendezvous;
        let arg = self.async_take().await;
        let call = AcceptedCall { rendezvous };
        let result = service(arg).await;
        call.replied();
        rendezvous.deposit_result(result);
    }

    /// Waits for a call and takes its argument: `Called -> Accepted`.
    #[cfg(feature = "async")]
    async fn async_take(&mut self) -> A {
        let rendezvous = self.rendezvous;
        rendezvous
            .slot
            .async_with_barrier(|_, slot| match slot.take_call() {
                Some(arg) => BarrierResult::Done(arg),
                None => BarrierResult::Wait(rendezvous.called.async_arm()),
            })
            .await
    }
}

/// A taken call whose reply is outstanding. Dropped without `replied`,
/// the callee has abandoned a caller that cannot be answered.
#[cfg(feature = "async")]
struct AcceptedCall<A, R, L: NestingLock + 'static>
where
    A: Send + 'static,
    R: Send + 'static,
{
    rendezvous: &'static RawRendezvous<A, R, L>,
}

#[cfg(feature = "async")]
impl<A, R, L: NestingLock + 'static> AcceptedCall<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    fn replied(self) {
        core::mem::forget(self);
    }
}

#[cfg(feature = "async")]
impl<A, R, L: NestingLock + 'static> Drop for AcceptedCall<A, R, L>
where
    A: Send + 'static,
    R: Send + 'static,
{
    fn drop(&mut self) {
        let _ = self.rendezvous;
        crate::runtime_error!(RuntimeError::RendezvousAbandoned);
    }
}
