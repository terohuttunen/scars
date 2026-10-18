use crate::kernel::Priority;
use crate::kernel::hal::CoreId;
pub use crate::sync::fifo::FIFO;
use crate::sync::{
    BarrierResult, CeilingLock, NestingLock, Notify, PreemptLock, Protected, TimedOut,
};
use crate::time::Instant;
use static_cell::ConstStaticCell;

pub type CeilingChannel<
    T,
    const CAPACITY: usize,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedChannel<T, CAPACITY, CeilingLock<CEILING, CORE>>;
pub type CeilingSender<
    T,
    const CAPACITY: usize,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedSender<T, CAPACITY, CeilingLock<CEILING, CORE>>;
pub type CeilingReceiver<
    T,
    const CAPACITY: usize,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedReceiver<T, CAPACITY, CeilingLock<CEILING, CORE>>;

pub type Channel<T, const CAPACITY: usize, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedChannel<T, CAPACITY, PreemptLock<CORE>>;
pub type Sender<T, const CAPACITY: usize, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedSender<T, CAPACITY, PreemptLock<CORE>>;
pub type Receiver<T, const CAPACITY: usize, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedReceiver<T, CAPACITY, PreemptLock<CORE>>;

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
pub struct LockedChannel<T, const CAPACITY: usize, L: NestingLock> {
    raw: ConstStaticCell<RawChannel<T, CAPACITY, L>>,
}

impl<T, const CAPACITY: usize, L: NestingLock> LockedChannel<T, CAPACITY, L> {
    /// An empty channel of `CAPACITY` slots. `CAPACITY` must be at least
    /// 1; zero fails to compile.
    pub const fn new() -> LockedChannel<T, CAPACITY, L> {
        LockedChannel {
            raw: ConstStaticCell::new(RawChannel::new()),
        }
    }

    /// Claim the channel and return its sending and receiving halves.
    /// The sender clones; the receiver is the channel's only one. Panics
    /// on a second call.
    pub fn split(&'static self) -> (LockedSender<T, CAPACITY, L>, LockedReceiver<T, CAPACITY, L>) {
        let channel: &'static RawChannel<T, CAPACITY, L> = self.raw.take();
        (LockedSender { channel }, LockedReceiver { channel })
    }
}

/// The ring and the two wait queues, reached through the halves that
/// [`LockedChannel::split`] returns.
struct RawChannel<T, const CAPACITY: usize, L: NestingLock> {
    fifo: Protected<FIFO<T, CAPACITY>, L>,
    senders: Notify<L>,
    receivers: Notify<L>,
}

// SAFETY: `RawChannel` is private to this module and built only by
// `LockedChannel::new`, inside the cell; it moves only as that unclaimed
// value, whose ring and wait queues are empty: an item and a waiter
// arrive only through the halves `split` returns, which reach the channel
// by `&'static` and never move it. The ring holds `T`, which is `Send`.
unsafe impl<T: Send, const CAPACITY: usize, L: NestingLock> Send for RawChannel<T, CAPACITY, L> {}

impl<T, const CAPACITY: usize, L: NestingLock> RawChannel<T, CAPACITY, L> {
    const fn new() -> RawChannel<T, CAPACITY, L> {
        RawChannel {
            fifo: Protected::new(FIFO::new()),
            senders: Notify::new(),
            receivers: Notify::new(),
        }
    }

    fn try_recv(&'static self) -> Result<T, TryRecvError> {
        self.fifo.with(|_, fifo| match fifo.pop() {
            Some(item) => {
                self.senders.notify_one();
                Ok(item)
            }
            None => Err(TryRecvError::Empty),
        })
    }

    fn recv(&'static self) -> T {
        self.fifo.with_barrier(|key, fifo| match fifo.pop() {
            Some(v) => {
                self.senders.notify_one();
                BarrierResult::Done(v)
            }
            None => BarrierResult::Wait(self.receivers.arm(key)),
        })
    }

    fn send(&'static self, item: T) {
        let mut item = Some(item);
        self.fifo
            .with_barrier(|key, fifo| match fifo.push(item.take().unwrap()) {
                Ok(()) => {
                    self.receivers.notify_one();
                    BarrierResult::Done(())
                }
                Err(returned) => {
                    item = Some(returned);
                    BarrierResult::Wait(self.senders.arm(key))
                }
            });
    }

    fn recv_until(&'static self, deadline: Instant) -> Result<T, TimedOut> {
        self.fifo
            .with_barrier_until(deadline, |key, fifo| match fifo.pop() {
                Some(v) => {
                    self.senders.notify_one();
                    BarrierResult::Done(v)
                }
                None => BarrierResult::Wait(self.receivers.arm(key)),
            })
    }

    fn send_until(&'static self, item: T, deadline: Instant) -> Result<(), SendUntilError<T>> {
        let mut item = Some(item);
        let outcome = self.fifo.with_barrier_until(deadline, |key, fifo| {
            match fifo.push(item.take().unwrap()) {
                Ok(()) => {
                    self.receivers.notify_one();
                    BarrierResult::Done(())
                }
                Err(returned) => {
                    item = Some(returned);
                    BarrierResult::Wait(self.senders.arm(key))
                }
            }
        });
        match outcome {
            Ok(()) => Ok(()),
            // A full ring hands the item straight back, so the last
            // closure run before a timeout restored it.
            Err(TimedOut) => Err(SendUntilError::TimedOut(item.take().unwrap())),
        }
    }

    fn try_send(&'static self, item: T) -> Result<(), TrySendError<T>> {
        self.fifo.with(|_, fifo| match fifo.push(item) {
            Ok(()) => {
                self.receivers.notify_one();
                Ok(())
            }
            Err(returned) => Err(TrySendError::Full(returned)),
        })
    }

    fn free(&self) -> usize {
        self.fifo.with(|_, fifo| fifo.free())
    }

    fn used(&self) -> usize {
        self.fifo.with(|_, fifo| fifo.used())
    }
}

pub struct LockedSender<T: 'static, const CAPACITY: usize, L: NestingLock + 'static> {
    channel: &'static RawChannel<T, CAPACITY, L>,
}

impl<T, const CAPACITY: usize, L: NestingLock> LockedSender<T, CAPACITY, L> {
    pub fn send(&self, t: T) {
        self.channel.send(t)
    }

    /// Like [`send`](Self::send), but bounded by `deadline`.
    /// Returns [`SendUntilError::TimedOut`] if the deadline elapses
    /// before a slot becomes free, handing the item back as
    /// [`try_send`](Self::try_send) does.
    pub fn send_until(&self, item: T, deadline: Instant) -> Result<(), SendUntilError<T>> {
        self.channel.send_until(item, deadline)
    }

    pub fn try_send(&self, item: T) -> Result<(), TrySendError<T>> {
        self.channel.try_send(item)
    }

    pub const fn capacity(&self) -> usize {
        CAPACITY
    }

    pub fn free(&self) -> usize {
        self.channel.free()
    }

    pub fn used(&self) -> usize {
        self.channel.used()
    }
}

// SAFETY: the halves reach the channel through `&'static`, from the
// contexts they move to; `L: Sync` excludes those contexts from one
// another on the value, and `T: Send` moves items between them.
unsafe impl<T: Send, const CAPACITY: usize, L: NestingLock + Sync> Send
    for LockedSender<T, CAPACITY, L>
{
}

// SAFETY: as for `Send`.
unsafe impl<T: Send, const CAPACITY: usize, L: NestingLock + Sync> Sync
    for LockedSender<T, CAPACITY, L>
{
}

impl<T, const CAPACITY: usize, L: NestingLock> Clone for LockedSender<T, CAPACITY, L> {
    fn clone(&self) -> Self {
        LockedSender {
            channel: self.channel,
        }
    }
}

pub struct LockedReceiver<T: 'static, const CAPACITY: usize, L: NestingLock + 'static> {
    channel: &'static RawChannel<T, CAPACITY, L>,
}

impl<T, const CAPACITY: usize, L: NestingLock> LockedReceiver<T, CAPACITY, L> {
    pub fn recv(&self) -> T {
        self.channel.recv()
    }

    /// Like [`recv`](Self::recv), but bounded by `deadline`.
    /// Returns `Err(TimedOut)` if the deadline elapses before an item
    /// arrives.
    pub fn recv_until(&self, deadline: Instant) -> Result<T, TimedOut> {
        self.channel.recv_until(deadline)
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        self.channel.try_recv()
    }

    pub const fn capacity(&self) -> usize {
        CAPACITY
    }

    pub fn free(&self) -> usize {
        self.channel.free()
    }

    pub fn used(&self) -> usize {
        self.channel.used()
    }
}

// SAFETY: as for `LockedSender`.
unsafe impl<T: Send, const CAPACITY: usize, L: NestingLock + Sync> Send
    for LockedReceiver<T, CAPACITY, L>
{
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
