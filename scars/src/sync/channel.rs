use crate::kernel::Priority;
use crate::kernel::hal::CoreId;
use crate::sync::atomic::{AtomicBool, Ordering};
pub use crate::sync::fifo::FIFO;
use crate::sync::{
    BarrierResult, CoreCeilingLock, CorePreemptLock, NestingLock, Notify, Protected, TimedOut,
};
use crate::time::Instant;

#[macro_export]
macro_rules! make_channel {
    ($ty:path, $size:expr, $prio:expr $(, core = $core:expr)?) => {{
        static mut CHANNEL: $crate::sync::channel::CeilingChannel<
            $ty,
            { $size },
            { $prio },
            { $crate::make_channel!(@core $($core)?) },
        > = $crate::sync::channel::CeilingChannel::new();

        unsafe { CHANNEL.split() }
    }};
    ($ty:path, $size:expr) => {{
        static mut CHANNEL: $crate::sync::channel::Channel<$ty, { $size }> =
            $crate::sync::channel::Channel::new();

        unsafe { CHANNEL.split() }
    }};
    (@core) => {$crate::CoreId::DEFAULT};
    (@core $core:expr) => { $core };
}

pub use make_channel;

pub type CeilingChannel<
    T,
    const CAPACITY: usize,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedChannel<T, CAPACITY, CoreCeilingLock<CEILING, CORE>>;
pub type CeilingSender<
    T,
    const CAPACITY: usize,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedSender<T, CAPACITY, CoreCeilingLock<CEILING, CORE>>;
pub type CeilingReceiver<
    T,
    const CAPACITY: usize,
    const CEILING: Priority,
    const CORE: CoreId = { CoreId::DEFAULT },
> = LockedReceiver<T, CAPACITY, CoreCeilingLock<CEILING, CORE>>;

pub type Channel<T, const CAPACITY: usize, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedChannel<T, CAPACITY, CorePreemptLock<CORE>>;
pub type Sender<T, const CAPACITY: usize, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedSender<T, CAPACITY, CorePreemptLock<CORE>>;
pub type Receiver<T, const CAPACITY: usize, const CORE: CoreId = { CoreId::DEFAULT }> =
    LockedReceiver<T, CAPACITY, CorePreemptLock<CORE>>;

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

pub struct LockedChannel<T, const CAPACITY: usize, L: NestingLock> {
    receiver_acquired: AtomicBool,
    fifo: Protected<FIFO<T, CAPACITY>, L>,
    senders: Notify<L>,
    receivers: Notify<L>,
}

impl<T, const CAPACITY: usize, L: NestingLock> LockedChannel<T, CAPACITY, L> {
    pub const fn new() -> LockedChannel<T, CAPACITY, L> {
        LockedChannel {
            receiver_acquired: AtomicBool::new(false),
            fifo: Protected::new(FIFO::new()),
            senders: Notify::new(),
            receivers: Notify::new(),
        }
    }

    pub fn try_recv(&'static self) -> Result<T, TryRecvError> {
        self.fifo.with(|_, fifo| match fifo.pop() {
            Some(item) => {
                self.senders.notify_one();
                Ok(item)
            }
            None => Err(TryRecvError::Empty),
        })
    }

    pub fn recv(&'static self) -> T {
        self.fifo.with_barrier(|key, fifo| match fifo.pop() {
            Some(v) => {
                self.senders.notify_one();
                BarrierResult::Done(v)
            }
            None => BarrierResult::Wait(self.receivers.arm(key)),
        })
    }

    pub fn send(&'static self, item: T) {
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

    /// Like [`recv`](Self::recv), but bounded by `deadline`.
    /// Returns `Err(TimedOut)` if the deadline elapses before an
    /// item arrives.
    pub fn recv_until(&'static self, deadline: Instant) -> Result<T, TimedOut> {
        self.fifo
            .with_barrier_until(deadline, |key, fifo| match fifo.pop() {
                Some(v) => {
                    self.senders.notify_one();
                    BarrierResult::Done(v)
                }
                None => BarrierResult::Wait(self.receivers.arm(key)),
            })
    }

    /// Like [`send`](Self::send), but bounded by `deadline`.
    /// Returns [`SendUntilError::TimedOut`] if the deadline elapses
    /// before a slot becomes free, handing the item back as
    /// [`try_send`](Self::try_send) does.
    pub fn send_until(&'static self, item: T, deadline: Instant) -> Result<(), SendUntilError<T>> {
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

    pub fn try_send(&'static self, item: T) -> Result<(), TrySendError<T>> {
        self.fifo.with(|_, fifo| match fifo.push(item) {
            Ok(()) => {
                self.receivers.notify_one();
                Ok(())
            }
            Err(returned) => Err(TrySendError::Full(returned)),
        })
    }

    pub const fn capacity(&self) -> usize {
        CAPACITY
    }

    pub fn free(&self) -> usize {
        self.fifo.with(|_, fifo| fifo.free())
    }

    pub fn used(&self) -> usize {
        self.fifo.with(|_, fifo| fifo.used())
    }

    pub fn receiver(&'static self) -> LockedReceiver<T, CAPACITY, L> {
        match self.receiver_acquired.compare_exchange(
            false,
            true,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => LockedReceiver { channel: self },
            Err(_) => panic!("Receiver already acquired"),
        }
    }

    pub fn sender(&'static self) -> LockedSender<T, CAPACITY, L> {
        LockedSender { channel: self }
    }

    pub fn split(
        &'static mut self,
    ) -> (LockedSender<T, CAPACITY, L>, LockedReceiver<T, CAPACITY, L>) {
        (self.sender(), self.receiver())
    }
}

pub struct LockedSender<T: 'static, const CAPACITY: usize, L: NestingLock + 'static> {
    channel: &'static LockedChannel<T, CAPACITY, L>,
}

impl<T, const CAPACITY: usize, L: NestingLock> LockedSender<T, CAPACITY, L> {
    pub fn send(&self, t: T) {
        self.channel.send(t)
    }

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
    channel: &'static LockedChannel<T, CAPACITY, L>,
}

impl<T, const CAPACITY: usize, L: NestingLock> LockedReceiver<T, CAPACITY, L> {
    pub fn recv(&self) -> T {
        self.channel.recv()
    }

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

impl<T, const CAPACITY: usize, L: NestingLock> Drop for LockedReceiver<T, CAPACITY, L> {
    fn drop(&mut self) {
        self.channel
            .receiver_acquired
            .store(false, Ordering::SeqCst);
    }
}

// SAFETY: as for `LockedSender`.
unsafe impl<T: Send, const CAPACITY: usize, L: NestingLock + Sync> Send
    for LockedReceiver<T, CAPACITY, L>
{
}
