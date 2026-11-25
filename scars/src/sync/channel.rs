use crate::kernel::Priority;
use crate::kernel::hal::CoreId;
pub use crate::sync::fifo::FIFO;
use crate::sync::{
    BarrierResult, CeilingLock, NestingLock, Notify, PreemptLock, Protected, TimedOut,
};
use crate::time::Instant;
use core::mem::MaybeUninit;
use static_cell::ConstStaticCell;

pub type CeilingChannel<
    T,
    const CAPACITY: usize,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedChannel<T, CAPACITY, CeilingLock<CEILING, CORE>>;

pub type Channel<T, const CAPACITY: usize, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedChannel<T, CAPACITY, PreemptLock<CORE>>;

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum TryRecvError {
    Empty,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum TrySendError<T> {
    Full(T),
}

/// Failure of a deadlined send. The channel stayed full until the
/// deadline; the item comes back, as with [`TrySendError`].
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum SendUntilError<T> {
    TimedOut(T),
}

/// Bounded FIFO channel from any number of senders to one receiver,
/// under the nesting lock `L`, claimed once by [`split`](Self::split).
/// Use the [`Channel`] / [`CeilingChannel`] aliases for the supported
/// configurations.
pub struct LockedChannel<T: 'static, const CAPACITY: usize, L: NestingLock> {
    /// The channel and its slots, which its ring borrows once
    /// [`split`](Self::split) claims them.
    cell: ConstStaticCell<(RawChannel<T, L>, [MaybeUninit<T>; CAPACITY])>,
}

impl<T, const CAPACITY: usize, L: NestingLock> LockedChannel<T, CAPACITY, L> {
    /// Fails compilation where evaluated for a zero `CAPACITY`, a channel
    /// that is always full.
    const CAPACITY_NONZERO: () = assert!(CAPACITY > 0, "Channel CAPACITY must be at least 1");

    /// An empty channel of `CAPACITY` slots. `CAPACITY` must be at least
    /// 1; zero fails to compile.
    pub const fn new() -> LockedChannel<T, CAPACITY, L> {
        let () = Self::CAPACITY_NONZERO;
        LockedChannel {
            cell: ConstStaticCell::new((
                RawChannel::new(),
                [const { MaybeUninit::uninit() }; CAPACITY],
            )),
        }
    }

    /// Claim the channel and return its sending and receiving halves.
    /// The sender clones; the receiver is the channel's only one. Panics
    /// on a second call.
    pub fn split(&'static self) -> (Sender<T>, Receiver<T>)
    where
        T: Send,
        L: Sync,
    {
        let (channel, slots) = self.cell.take();
        *channel.fifo.get_mut() = FIFO::from_slice(slots);
        let channel: &'static RawChannel<T, L> = channel;
        (Sender { channel }, Receiver { channel })
    }
}

/// The ring and the two wait queues, reached through the halves that
/// [`LockedChannel::split`] returns.
struct RawChannel<T: 'static, L: NestingLock> {
    /// The ring; over no slots until `split` lends it the channel's.
    fifo: Protected<FIFO<T, &'static mut [MaybeUninit<T>]>, L>,
    senders: Notify<L>,
    receivers: Notify<L>,
}

// SAFETY: `RawChannel` is private to this module and built only by
// `LockedChannel::new`, inside the cell; it moves only as that unclaimed
// value, whose ring and wait queues are empty: an item and a waiter
// arrive only through the halves `split` returns, which reach the channel
// by `&'static` and never move it. The ring's slots hold `T`, which is
// `Send`.
unsafe impl<T: Send, L: NestingLock> Send for RawChannel<T, L> {}

impl<T, L: NestingLock> RawChannel<T, L> {
    const fn new() -> RawChannel<T, L> {
        RawChannel {
            fifo: Protected::new(FIFO::empty_slice()),
            senders: Notify::new(),
            receivers: Notify::new(),
        }
    }
}

/// A channel's operations over its item type. [`Sender`] and
/// [`Receiver`] dispatch through it; the lock stays in the implementing
/// [`RawChannel`].
trait ChannelOps<T>: Sync {
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn send(&'static self, item: T);
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn send_until(&'static self, item: T, deadline: Instant) -> Result<(), SendUntilError<T>>;
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn try_send(&'static self, item: T) -> Result<(), TrySendError<T>>;
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn recv(&'static self) -> T;
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn recv_until(&'static self, deadline: Instant) -> Result<T, TimedOut>;
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn try_recv(&'static self) -> Result<T, TryRecvError>;
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn capacity(&self) -> usize;
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn free(&self) -> usize;
    #[cfg_attr(feature = "track-locks", track_caller)]
    fn used(&self) -> usize;
}

impl<T: Send, L: NestingLock + Sync> ChannelOps<T> for RawChannel<T, L> {
    fn try_recv(&'static self) -> Result<T, TryRecvError> {
        self.fifo.with(|key, fifo| match fifo.pop() {
            Some(item) => {
                self.senders.notify_one_with_key(key);
                Ok(item)
            }
            None => Err(TryRecvError::Empty),
        })
    }

    fn recv(&'static self) -> T {
        self.fifo.with_barrier(|key, fifo| match fifo.pop() {
            Some(v) => {
                self.senders.notify_one_with_key(key);
                BarrierResult::Done(v)
            }
            None => BarrierResult::Wait(self.receivers.arm(key)),
        })
    }

    fn send(&'static self, item: T) {
        // `item` holds the value on every pass: a full ring hands it back,
        // and a push ends the barrier.
        let mut item = Some(item);
        self.fifo.with_barrier(
            |key, fifo| match item.take().map(|value| fifo.push(value)) {
                Some(Err(returned)) => {
                    item = Some(returned);
                    BarrierResult::Wait(self.senders.arm(key))
                }
                Some(Ok(())) | None => {
                    self.receivers.notify_one_with_key(key);
                    BarrierResult::Done(())
                }
            },
        );
    }

    fn recv_until(&'static self, deadline: Instant) -> Result<T, TimedOut> {
        self.fifo
            .with_barrier_until(deadline, |key, fifo| match fifo.pop() {
                Some(v) => {
                    self.senders.notify_one_with_key(key);
                    BarrierResult::Done(v)
                }
                None => BarrierResult::Wait(self.receivers.arm(key)),
            })
    }

    fn send_until(&'static self, item: T, deadline: Instant) -> Result<(), SendUntilError<T>> {
        // `item` holds the value on every pass: a full ring hands it back,
        // and a push ends the barrier.
        let mut item = Some(item);
        let outcome = self.fifo.with_barrier_until(deadline, |key, fifo| {
            match item.take().map(|value| fifo.push(value)) {
                Some(Err(returned)) => {
                    item = Some(returned);
                    BarrierResult::Wait(self.senders.arm(key))
                }
                Some(Ok(())) | None => {
                    self.receivers.notify_one_with_key(key);
                    BarrierResult::Done(())
                }
            }
        });
        // A timeout follows a pass that found the ring full and restored
        // the item.
        match (outcome, item) {
            (Err(TimedOut), Some(item)) => Err(SendUntilError::TimedOut(item)),
            _ => Ok(()),
        }
    }

    fn try_send(&'static self, item: T) -> Result<(), TrySendError<T>> {
        self.fifo.with(|key, fifo| match fifo.push(item) {
            Ok(()) => {
                self.receivers.notify_one_with_key(key);
                Ok(())
            }
            Err(returned) => Err(TrySendError::Full(returned)),
        })
    }

    fn capacity(&self) -> usize {
        self.fifo.with(|_, fifo| fifo.capacity())
    }

    fn free(&self) -> usize {
        self.fifo.with(|_, fifo| fifo.free())
    }

    fn used(&self) -> usize {
        self.fifo.with(|_, fifo| fifo.used())
    }
}

/// Sending half of a channel, returned by [`LockedChannel::split`].
/// Every clone sends into the same channel.
pub struct Sender<T: 'static> {
    channel: &'static dyn ChannelOps<T>,
}

impl<T> Sender<T> {
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn send(&self, t: T) {
        self.channel.send(t)
    }

    /// Like [`send`](Self::send), but bounded by `deadline`.
    /// Returns [`SendUntilError::TimedOut`] if the deadline elapses
    /// before a slot becomes free, handing the item back as
    /// [`try_send`](Self::try_send) does.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn send_until(&self, item: T, deadline: Instant) -> Result<(), SendUntilError<T>> {
        self.channel.send_until(item, deadline)
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_send(&self, item: T) -> Result<(), TrySendError<T>> {
        self.channel.try_send(item)
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn capacity(&self) -> usize {
        self.channel.capacity()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn free(&self) -> usize {
        self.channel.free()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn used(&self) -> usize {
        self.channel.used()
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Sender {
            channel: self.channel,
        }
    }
}

/// Receiving half of a channel, returned by [`LockedChannel::split`].
pub struct Receiver<T: 'static> {
    channel: &'static dyn ChannelOps<T>,
}

impl<T> Receiver<T> {
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn recv(&self) -> T {
        self.channel.recv()
    }

    /// Like [`recv`](Self::recv), but bounded by `deadline`.
    /// Returns `Err(TimedOut)` if the deadline elapses before an item
    /// arrives.
    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn recv_until(&self, deadline: Instant) -> Result<T, TimedOut> {
        self.channel.recv_until(deadline)
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        self.channel.try_recv()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn capacity(&self) -> usize {
        self.channel.capacity()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn free(&self) -> usize {
        self.channel.free()
    }

    #[cfg_attr(feature = "track-locks", track_caller)]
    pub fn used(&self) -> usize {
        self.channel.used()
    }
}

/// `LockedChannel::new` rejects a zero `CAPACITY`.
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::sync::channel::Channel;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = Channel::<u32, 0>::new();
/// }
/// ```
#[cfg(doctest)]
struct NewRejectsZeroCapacity;
