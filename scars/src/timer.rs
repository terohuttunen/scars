//! Timer sets: user timers multiplexed onto one kernel timer.
//!
//! A [`TimerSet`] holds one timer per element of a tuple of closures.
//! Behind the set are one [`EventTimer`] and one event handler at `PRIO`
//! on `CORE`. The kernel timer is armed for the earliest deadline in the
//! set and raises the handler when it elapses; the handler runs the
//! closure of every timer whose deadline has passed, writes the deadline
//! the closure returns back into that timer, and re-arms the kernel timer
//! for the earliest deadline that remains. A set therefore holds one
//! node in the kernel's timer queue whatever its arity.
//!
//! A closure receives the deadline that expired and returns the next
//! one, or `None` to leave the timer disarmed. Periodic behaviour and
//! its policy are the closure's: `Some(deadline + period)` keeps the
//! phase and catches up after a stall, `Some(Instant::now() + period)`
//! slips, `None` stops. A returned deadline already passed expires on
//! the handler's next pass.
//!
//! A timer is armed and cancelled through its [`TimerHandle`] handle, from any
//! context on `CORE`. The handle writes the timer's slot under the
//! interrupt lock and raises the handler, which applies it on its next
//! pass: a deadline already passed runs the closure on that pass. A
//! write made while the timer's closure runs stands over the deadline
//! the closure returns.
//!
//! Closures run in the handler's interrupt context at `PRIO`, mutually
//! exclusive with each other and with the set's own bookkeeping, and may
//! not block. They see the handler's local storage: the builder links
//! cells into it or joins a storage group, as a handler's builder does.
//!
//! ```rust,ignore
//! type TimersF = impl TimerTuple;
//! static TIMERS: TimerSet<{ Priority::interrupt(1) }, TimersF> = TimerSet::new();
//!
//! #[scars::init]
//! #[define_opaque(TimersF)]
//! fn init() {
//!     let (blink, sample) = TIMERS.init().attach((
//!         |deadline| { toggle_led(); Some(deadline + Duration::from_millis(500)) },
//!         |_| { let _ = samples.try_send(read_adc()); None },
//!     ));
//!     let now = Instant::now();
//!     blink.arm(now + Duration::from_millis(500));
//!     sample.arm(now + Duration::from_secs(1));
//! }
//! ```

use crate::cell::LockedCell;
use crate::events::{Events, raw::RawEventHandler, sender::EventReceiver};
use crate::kernel::hal::{self, CoreId};
use crate::kernel::scheduler::EventTimer;
use crate::local::{
    ConstLocalCell, Joined, Linked, LocalCell, OwnStorage, SharedStorage, Unlinked,
};
use crate::priority::Priority;
use crate::sync::CoreInterruptLock;
use crate::task::EventHandlerExecutorHandle;
use crate::time::Instant;
use crate::tuple::for_each_arity;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::pin::Pin;
use static_cell::ConstStaticCell;

/// Event the kernel timer sends to the set's handler when the earliest
/// deadline elapses.
const EXPIRED: Events = 1 << 0;

/// Event a [`TimerHandle`] sends to the set's handler after writing its slot.
const RECONFIGURED: Events = 1 << 1;

/// A closure run by the set's handler when its timer expires, with the
/// deadline that expired. Returns the next deadline, or `None` to leave
/// the timer disarmed.
pub trait TimerFn: FnMut(Instant) -> Option<Instant> + Send + 'static {}

impl<F: FnMut(Instant) -> Option<Instant> + Send + 'static> TimerFn for F {}

mod sealed {
    /// Supertrait of [`TimerTuple`](super::TimerTuple), implemented by the
    /// tuples of this module. A type outside the crate implements no
    /// `TimerTuple`.
    pub trait Sealed {}
}

/// A tuple of closures, `(F0,)` through `(F0, …, F11)`, one timer each.
/// Sealed: a set's builder and its handler reach
/// [`States`](Self::States) from different contexts.
pub trait TimerTuple: sealed::Sealed + Send + 'static {
    /// One [`TimerState`] per element, in tuple order.
    type States: AsRef<[TimerState]> + 'static;

    /// The states with every timer disarmed.
    const INIT: Self::States;

    /// One [`TimerHandle`] per element, in tuple order.
    type Timers;

    /// The handles, with `timer(index)` producing element `index`'s.
    fn timers(timer: &dyn Fn(usize) -> TimerHandle) -> Self::Timers;

    /// Run the closure of element `index`, which is below the arity,
    /// with the deadline that expired.
    fn run(&mut self, index: usize, deadline: Instant) -> Option<Instant>;
}

/// The state of one timer.
///
/// `Idle` to `Armed` by [`TimerHandle::arm`]; `Armed` or `Running` to `Idle`
/// by [`TimerHandle::cancel`]; `Armed` to `Running` by the handler's pass at
/// expiry; `Running` to the closure's result by the same pass, unless
/// `arm` or `cancel` moved it while the closure ran.
#[derive(Copy, Clone)]
enum Slot {
    Idle,
    Armed(Instant),
    Running,
}

/// The slot of one timer in a [`TimerSet`].
pub struct TimerState {
    /// Written by the [`TimerHandle`] handle from any context on the set's
    /// core, and by the set's handler at expiry and after the closure;
    /// all under the interrupt lock.
    slot: LockedCell<Slot, CoreInterruptLock>,
}

impl TimerState {
    const fn new() -> TimerState {
        TimerState {
            slot: LockedCell::new(Slot::Idle),
        }
    }
}

/// The earlier of `earliest` and `deadline`.
fn earlier(earliest: Option<Instant>, deadline: Instant) -> Option<Instant> {
    Some(earliest.map_or(deadline, |e| e.min(deadline)))
}

/// A set behind its `PRIO` and `CORE`: the handler, the kernel timer,
/// the slots and the closures. Lives in the [`TimerSet`]'s cell; the
/// handler's argument is its address.
struct RawTimerSet<Fns: TimerTuple> {
    /// The set's handler, running `dispatch`.
    handler: RawEventHandler,
    /// The kernel timer, armed by `dispatch` alone for the earliest
    /// deadline in the set.
    event_timer: EventTimer,
    states: Fns::States,
    /// Written by [`TimerSetBuilder::attach`] before a handle exists to
    /// raise the handler; read and run by the handler alone from then on.
    fns: UnsafeCell<MaybeUninit<Fns>>,
}

// SAFETY: `states` is a tuple's `[TimerState; N]`, `TimerTuple` being
// sealed. Its slots are reached through the set's handles, which check
// the set's core, and by its handler, which runs there; a context
// holding the set elsewhere, the builder's, writes `fns` and the
// handler's storage and reaches no slot. `handler` and `event_timer` are
// `Send`, and `fns` holds `Fns: Send`.
unsafe impl<Fns: TimerTuple> Send for RawTimerSet<Fns> {}

impl<Fns: TimerTuple> RawTimerSet<Fns> {
    const fn new(priority: Priority, core: CoreId, handler_fn: fn(*mut ())) -> Self {
        RawTimerSet {
            handler: RawEventHandler::new(priority, core, handler_fn),
            event_timer: EventTimer::new(core),
            states: Fns::INIT,
            fns: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// Install the set's own address as its handler's argument.
    ///
    /// # Safety
    /// The set must never move afterwards.
    unsafe fn init(&mut self) {
        let arg_ptr = self as *mut Self as *mut ();
        // SAFETY: `dispatch` casts the pointer back to `Self`, whose
        // handler-side state is synchronized for any context.
        unsafe { self.handler.init(arg_ptr) };
    }
}

/// One pass of a set's handler: for every expired timer, run its
/// closure through `run` and write the returned deadline into the slot;
/// then arm the kernel timer for the earliest deadline left in `states`.
/// O(n) in the set's timers. The interrupt lock is held per slot for a
/// constant-time step; the closures, the clock read and the kernel
/// re-arm run with interrupts enabled.
///
/// A slot written by a [`TimerHandle`] while this pass runs, by an interrupt
/// above the handler's priority, raised the handler again, so the next
/// pass reads it.
fn dispatch_pass(
    handler: &'static RawEventHandler,
    event_timer: Pin<&'static EventTimer>,
    states: &[TimerState],
    run: &mut dyn FnMut(usize, Instant) -> Option<Instant>,
) {
    handler.consume_events(EXPIRED | RECONFIGURED);

    let now = Instant::now();
    let mut earliest: Option<Instant> = None;
    for (index, state) in states.iter().enumerate() {
        // Under the interrupt lock against the handle's writes: an
        // expired timer moves to `Running` in the step that decides
        // to run it, so a later `arm` or `cancel` is told apart from
        // the closure's result.
        let fired = CoreInterruptLock::with(|ikey| match state.slot.get(ikey) {
            Slot::Armed(deadline) if deadline <= now => {
                state.slot.set(ikey, Slot::Running);
                Some(deadline)
            }
            Slot::Armed(deadline) => {
                earliest = earlier(earliest, deadline);
                None
            }
            Slot::Idle | Slot::Running => None,
        });

        let Some(deadline) = fired else {
            continue;
        };

        let next = run(index, deadline);

        CoreInterruptLock::with(|ikey| {
            if let Slot::Running = state.slot.get(ikey) {
                state.slot.set(ikey, next.map_or(Slot::Idle, Slot::Armed));
            }
            if let Slot::Armed(deadline) = state.slot.get(ikey) {
                earliest = earlier(earliest, deadline);
            }
        });
    }

    match earliest {
        Some(deadline) => event_timer.arm(deadline, handler.sender(), EXPIRED),
        None => event_timer.cancel(),
    }
}

/// A set of timers, one per element of `Fns`, sharing one kernel timer
/// and one event handler at `PRIO` on `CORE`. `PRIO` must be an
/// interrupt priority up to `MAX_INTERRUPT_PRIORITY`; asserted by `new`.
pub struct TimerSet<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId = { CoreId::DEFAULT }>
{
    raw: ConstStaticCell<RawTimerSet<Fns>>,
}

impl<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId> TimerSet<PRIO, Fns, CORE> {
    /// Fails compilation where evaluated for a `PRIO` other than an
    /// interrupt priority up to `MAX_INTERRUPT_PRIORITY`.
    const PRIO_SUPPORTED: () = {
        assert!(
            PRIO.is_interrupt(),
            "Timer set priority must be an interrupt priority"
        );
        assert!(
            PRIO.is_supported(),
            "Timer set priority must be at most MAX_INTERRUPT_PRIORITY"
        );
    };

    /// `PRIO` must be an interrupt priority up to
    /// `MAX_INTERRUPT_PRIORITY`; any other fails to compile.
    pub const fn new() -> TimerSet<PRIO, Fns, CORE> {
        let () = Self::PRIO_SUPPORTED;
        TimerSet {
            raw: ConstStaticCell::new(RawTimerSet::new(PRIO, CORE, dispatch::<Fns>)),
        }
    }

    /// Claim the set and return its builder. Panics on a second call.
    pub fn init(&'static self) -> TimerSetBuilder<PRIO, Fns, CORE> {
        let raw = self.raw.take();
        // SAFETY: the set stays in its static cell.
        unsafe { raw.init() };
        TimerSetBuilder {
            raw,
            _storage: PhantomData,
        }
    }
}

/// `TimerSet::new` rejects a thread priority.
///
/// ```compile_fail,E0080
/// #![no_std]
/// #![no_main]
///
/// use scars::Priority;
/// use scars::time::Instant;
/// use scars::timer::TimerSet;
///
/// #[unsafe(no_mangle)]
/// fn build() {
///     let _ = TimerSet::<{ Priority::thread(1) }, (fn(Instant) -> Option<Instant>,)>::new();
/// }
/// ```
#[cfg(doctest)]
struct NewRejectsPrio;

/// Configures a [`TimerSet`] between `init` and `attach`. `S` is the
/// storage state: the builder links cells into the set's storage or
/// joins a storage group, never both.
#[must_use = "a claimed set has no timers until `attach`"]
pub struct TimerSetBuilder<
    const PRIO: Priority,
    Fns: TimerTuple,
    const CORE: CoreId = { CoreId::DEFAULT },
    S = Unlinked,
> {
    raw: &'static mut RawTimerSet<Fns>,
    _storage: PhantomData<S>,
}

impl<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId> TimerSetBuilder<PRIO, Fns, CORE> {
    /// Join `group`: the set's closures resolve every entry through the
    /// group's list. See [`crate::local`].
    pub fn share_storage_with(
        self,
        group: SharedStorage<PRIO, CORE>,
    ) -> TimerSetBuilder<PRIO, Fns, CORE, Joined> {
        self.raw.handler.local_storage().join(group.storage());
        self.into_state()
    }
}

impl<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId, S: OwnStorage>
    TimerSetBuilder<PRIO, Fns, CORE, S>
{
    /// Initialize `cell` with `init` and link it into the set's storage.
    /// Raises `RuntimeError::LocalStorageDuplicate` if the storage holds an
    /// entry of type `T`. `init` runs in the calling context and its value
    /// moves to the handler's.
    pub fn with_local<T: Send + 'static>(
        self,
        cell: &'static LocalCell<T>,
        init: impl FnOnce() -> T,
    ) -> TimerSetBuilder<PRIO, Fns, CORE, Linked> {
        self.raw
            .handler
            .local_storage()
            .head()
            .put_init_with(cell, init);
        self.into_state()
    }

    /// Take `cell` and link it into the set's storage. Raises
    /// `RuntimeError::LocalStorageDuplicate` if the storage holds an entry
    /// of type `T`.
    pub fn with_const_local<T: 'static>(
        self,
        cell: &'static ConstLocalCell<T>,
    ) -> TimerSetBuilder<PRIO, Fns, CORE, Linked> {
        self.raw.handler.local_storage().head().put_take(cell);
        self.into_state()
    }
}

impl<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId, S>
    TimerSetBuilder<PRIO, Fns, CORE, S>
{
    /// The builder in storage state `T`.
    fn into_state<T>(self) -> TimerSetBuilder<PRIO, Fns, CORE, T> {
        TimerSetBuilder {
            raw: self.raw,
            _storage: PhantomData,
        }
    }

    /// Make `executor` the one that
    /// [`LocalExecutor`](crate::local::LocalExecutor) resolves in the
    /// set's context. `executor` runs at `PRIO` on `CORE`, so it never
    /// interleaves with the set.
    pub fn with_executor(self, executor: &EventHandlerExecutorHandle<PRIO, CORE>) -> Self {
        // SAFETY: the executor runs at `PRIO` on `CORE`, the set's, and the
        // set's handler has not run: no handle raises it before `attach`.
        unsafe { self.raw.handler.set_executor(executor.handle()) };
        self
    }

    /// Install `fns` and return the handles in tuple order.
    pub fn attach(self, fns: Fns) -> Fns::Timers {
        self.raw.fns.get_mut().write(fns);
        let raw: &'static RawTimerSet<Fns> = self.raw;
        Fns::timers(&|index| TimerHandle {
            handler: &raw.handler,
            state: &raw.states.as_ref()[index],
        })
    }
}

/// `TimerSetBuilder::with_local` does not link a value that is not
/// `Send`.
///
/// ```compile_fail,E0277
/// #![no_std]
///
/// use core::marker::PhantomData;
/// use scars::Priority;
/// use scars::local::LocalCell;
/// use scars::time::Instant;
/// use scars::timer::TimerSetBuilder;
///
/// struct Token(PhantomData<*const ()>);
///
/// static TOKEN: LocalCell<Token> = LocalCell::new();
///
/// fn link(builder: TimerSetBuilder<{ Priority::interrupt(1) }, (fn(Instant) -> Option<Instant>,)>) {
///     let _ = builder.with_local(&TOKEN, || Token(PhantomData));
/// }
/// ```
#[cfg(doctest)]
struct WithLocalTakesSend;

/// `TimerSetBuilder` links cells into its own storage or joins a storage
/// group, never both.
///
/// ```compile_fail,E0599
/// #![no_std]
///
/// use scars::local::{ConstLocalCell, SharedStorage};
/// use scars::time::Instant;
/// use scars::timer::TimerSetBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: TimerSetBuilder<{ Priority::interrupt(1) }, (fn(Instant) -> Option<Instant>,)>,
///     group: SharedStorage<{ Priority::interrupt(1) }, { CoreId::DEFAULT }>,
/// ) {
///     let _ = builder.with_const_local(&CELL).share_storage_with(group);
/// }
/// ```
///
/// ```compile_fail,E0599
/// #![no_std]
///
/// use scars::local::{ConstLocalCell, SharedStorage};
/// use scars::time::Instant;
/// use scars::timer::TimerSetBuilder;
/// use scars::{CoreId, Priority};
///
/// static CELL: ConstLocalCell<u32> = ConstLocalCell::new(0);
///
/// fn build(
///     builder: TimerSetBuilder<{ Priority::interrupt(1) }, (fn(Instant) -> Option<Instant>,)>,
///     group: SharedStorage<{ Priority::interrupt(1) }, { CoreId::DEFAULT }>,
/// ) {
///     let _ = builder.share_storage_with(group).with_const_local(&CELL);
/// }
/// ```
#[cfg(doctest)]
struct LinksOrJoins;

/// Handler body: a [`dispatch_pass`] over the set's slots, running the
/// closures from `fns`.
fn dispatch<Fns: TimerTuple>(raw_ptr: *mut ()) {
    // SAFETY: `raw_ptr` is the set's own address, installed by `init`;
    // the set lives in a static cell.
    let raw = unsafe { &*(raw_ptr as *const RawTimerSet<Fns>) };
    // SAFETY: the set never moves.
    let event_timer = unsafe { Pin::new_unchecked(&raw.event_timer) };
    dispatch_pass(
        &raw.handler,
        event_timer,
        raw.states.as_ref(),
        &mut |index, deadline| {
            // SAFETY: `attach` wrote the closures before a handle could
            // raise the handler, and the handler is the only context that
            // reaches them: it is mutually exclusive with itself.
            let fns = unsafe { (*raw.fns.get()).assume_init_mut() };
            fns.run(index, deadline)
        },
    );
}

/// Handle to one timer of a [`TimerSet`]. `Copy`; usable from any
/// context on the set's core. Every method raises
/// [`RuntimeError::WrongCore`](crate::fault::RuntimeError::WrongCore) on
/// another core.
#[derive(Copy, Clone)]
pub struct TimerHandle {
    /// The set's handler, raised by every write; its `core` is the
    /// timer's.
    handler: &'static RawEventHandler,
    state: &'static TimerState,
}

// SAFETY: `deadline` and `set` alone reach `state`, each after checking
// the set's core, `handler.core`, before taking that core's interrupt
// lock; the set's handler, the slot's other writer, runs on that core.
unsafe impl Send for TimerHandle {}
unsafe impl Sync for TimerHandle {}

impl TimerHandle {
    /// Arm to run at `deadline`. Replaces the previous arming, and the
    /// deadline the closure returns when it is running. A `deadline`
    /// already passed runs the closure on the handler's next pass.
    pub fn arm(self, deadline: Instant) {
        self.set(Slot::Armed(deadline));
    }

    /// Disarm. The closure does not run for the cancelled arming, except
    /// for a run the handler has already begun, whose returned deadline
    /// is then discarded.
    pub fn cancel(self) {
        self.set(Slot::Idle);
    }

    /// Whether a deadline is set. `false` while the closure runs.
    pub fn is_armed(self) -> bool {
        self.deadline().is_some()
    }

    /// The next expiry; `None` when disarmed or while the closure runs.
    pub fn deadline(self) -> Option<Instant> {
        hal::check_core(self.handler.core);
        match CoreInterruptLock::with(|ikey| self.state.slot.get(ikey)) {
            Slot::Armed(deadline) => Some(deadline),
            Slot::Idle | Slot::Running => None,
        }
    }

    /// Write `slot` under the interrupt lock and raise the handler to
    /// apply it. One copy, shared by `arm` and `cancel`.
    #[inline(never)]
    fn set(self, slot: Slot) {
        hal::check_core(self.handler.core);
        CoreInterruptLock::with(|ikey| self.state.slot.set(ikey, slot));
        self.handler.send_events(RECONFIGURED);
    }
}

/// The type of one handle, for the `Timers` tuple.
macro_rules! timer_ty {
    ($F:ident) => {
        TimerHandle
    };
}

/// `TimerTuple` and its `Sealed` supertrait for one tuple arity. The
/// attributes go on the `TimerTuple` impl, see [`for_each_arity!`].
macro_rules! impl_timer_tuple {
    ([$(#[$attr:meta])*] $($idx:tt $F:ident),+) => {
        impl<$($F: TimerFn),+> sealed::Sealed for ($($F,)+) {}

        $(#[$attr])*
        impl<$($F: TimerFn),+> TimerTuple for ($($F,)+) {
            type States = [TimerState; [$($idx),+].len()];

            const INIT: Self::States = [const { TimerState::new() }; [$($idx),+].len()];

            type Timers = ($(timer_ty!($F),)+);

            fn timers(timer: &dyn Fn(usize) -> TimerHandle) -> Self::Timers {
                ($(timer($idx),)+)
            }

            fn run(&mut self, index: usize, deadline: Instant) -> Option<Instant> {
                match index {
                    $($idx => (self.$idx)(deadline),)+
                    _ => ::core::unreachable!("timer index past the set's arity"),
                }
            }
        }
    };
}

for_each_arity!(impl_timer_tuple; 0 F, 1 F1, 2 F2, 3 F3, 4 F4, 5 F5, 6 F6, 7 F7, 8 F8, 9 F9, 10 F10, 11 F11);

/// A type outside the crate implements no `TimerTuple`: a set's builder
/// and its handler reach its `States` from different contexts.
///
/// ```compile_fail,E0277
/// #![no_std]
/// #![no_main]
///
/// use core::cell::Cell;
/// use scars::Priority;
/// use scars::time::Instant;
/// use scars::timer::{TimerHandle, TimerSet, TimerState, TimerTuple};
///
/// struct States {
///     slots: [TimerState; 1],
///     reads: Cell<u32>,
/// }
///
/// impl AsRef<[TimerState]> for States {
///     fn as_ref(&self) -> &[TimerState] {
///         self.reads.set(self.reads.get() + 1);
///         &self.slots
///     }
/// }
///
/// struct Forged;
///
/// impl TimerTuple for Forged {
///     type States = States;
///
///     const INIT: States = States {
///         slots: <(fn(Instant) -> Option<Instant>,) as TimerTuple>::INIT,
///         reads: Cell::new(0),
///     };
///
///     type Timers = TimerHandle;
///
///     fn timers(timer: &dyn Fn(usize) -> TimerHandle) -> TimerHandle {
///         timer(0)
///     }
///
///     fn run(&mut self, _index: usize, _deadline: Instant) -> Option<Instant> {
///         None
///     }
/// }
///
/// static SET: TimerSet<{ Priority::interrupt(1) }, Forged> = TimerSet::new();
///
/// #[unsafe(no_mangle)]
/// fn attach() -> TimerHandle {
///     SET.init().attach(Forged)
/// }
/// ```
#[cfg(doctest)]
struct SealedTimerTuple;

#[cfg(all(test, feature = "khal-test"))]
mod tests {
    use super::*;
    use crate::khal;
    use crate::sync::atomic::{AtomicU32, Ordering};
    use crate::sync::{InterruptLock, OnceLock};
    use crate::time::Duration;

    const PRIO: Priority = Priority::interrupt(1);
    const PERIOD: Duration = Duration::from_ticks(100);

    type OnceF = impl TimerTuple;

    /// The mock clock drives the kernel timer: arming programs the alarm
    /// for the deadline, crossing it runs the closure once, and a closure
    /// returning `None` leaves the timer disarmed.
    #[test_case]
    #[define_opaque(OnceF)]
    fn a_one_shot_runs_once_when_the_clock_crosses_its_deadline() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        static SET: TimerSet<PRIO, OnceF> = TimerSet::new();

        let (timer,) = SET.init().attach((|_| {
            RUNS.fetch_add(1, Ordering::SeqCst);
            None
        },));
        let deadline = Instant::now() + PERIOD;
        timer.arm(deadline);
        assert!(timer.is_armed());

        // The handler's pass arms the kernel timer.
        khal::pump();
        assert_eq!(khal::state().wakeup, Some(deadline.as_ticks()));

        khal::advance(PERIOD.as_ticks() - 1);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 0);

        khal::advance(1);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 1);
        assert!(!timer.is_armed());
        assert_eq!(khal::state().wakeup, None);
    }

    type PeriodicF = impl TimerTuple;

    /// A closure returning `deadline + period` runs once per period, and
    /// after a stall runs once per missed period on consecutive passes;
    /// `cancel` from outside stops it.
    #[test_case]
    #[define_opaque(PeriodicF)]
    fn a_returned_deadline_re_arms_and_a_past_one_expires_on_the_next_pass() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        static SET: TimerSet<PRIO, PeriodicF> = TimerSet::new();

        let (timer,) = SET.init().attach((|deadline| {
            RUNS.fetch_add(1, Ordering::SeqCst);
            Some(deadline + PERIOD)
        },));
        let first = Instant::now() + PERIOD;
        timer.arm(first);
        khal::pump();

        khal::advance(PERIOD.as_ticks());
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 1);
        assert_eq!(timer.deadline(), Some(first + PERIOD));

        // Two and a half periods later: the pass runs the closure once and
        // arms the kernel timer for the returned deadline, already past.
        khal::advance(PERIOD.as_ticks() * 5 / 2);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 2);
        assert_eq!(timer.deadline(), Some(first + PERIOD * 2u64));

        // The next pass catches up that period without the clock moving;
        // the deadline it returns is ahead of the clock, so the pass
        // after it runs nothing.
        khal::advance(0);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 3);
        assert_eq!(timer.deadline(), Some(first + PERIOD * 3u64));
        khal::advance(0);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 3);

        timer.cancel();
        khal::pump();
        assert!(!timer.is_armed());
        assert_eq!(khal::state().wakeup, None);

        khal::advance(PERIOD.as_ticks() * 10);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 3);
    }

    type RepeatF = impl TimerTuple;

    /// A closure returning the deadline that just expired is armed
    /// again for it: expiry took the kernel timer out of its queue, so
    /// an arming for the deadline it held re-queues it.
    #[test_case]
    #[define_opaque(RepeatF)]
    fn a_returned_deadline_equal_to_the_expired_one_re_arms() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        static SET: TimerSet<PRIO, RepeatF> = TimerSet::new();

        let (timer,) = SET.init().attach((|deadline| {
            RUNS.fetch_add(1, Ordering::SeqCst);
            Some(deadline)
        },));
        let first = Instant::now() + PERIOD;
        timer.arm(first);
        khal::pump();

        khal::advance(PERIOD.as_ticks());
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 1);
        assert_eq!(khal::state().wakeup, Some(first.as_ticks()));

        khal::advance(0);
        khal::pump();
        assert_eq!(RUNS.load(Ordering::SeqCst), 2);

        timer.cancel();
        khal::pump();
        assert_eq!(khal::state().wakeup, None);
    }

    type RacedF = impl TimerTuple;

    /// An `arm` while the closure runs stands over the returned deadline.
    #[test_case]
    #[define_opaque(RacedF)]
    fn an_arm_during_the_closure_stands_over_the_returned_deadline() {
        static TIMER: OnceLock<TimerHandle, InterruptLock> = OnceLock::new();
        static SET: TimerSet<PRIO, RacedF> = TimerSet::new();

        let (timer,) = SET.init().attach((|deadline| {
            let timer = *TIMER.get().unwrap();
            assert!(!timer.is_armed());
            timer.arm(deadline + PERIOD * 5u64);
            Some(deadline + PERIOD)
        },));
        TIMER.set(timer).ok().unwrap();
        let first = Instant::now() + PERIOD;
        timer.arm(first);
        khal::pump();

        khal::advance(PERIOD.as_ticks());
        khal::pump();
        assert_eq!(timer.deadline(), Some(first + PERIOD * 5u64));
        assert_eq!(
            khal::state().wakeup,
            Some((first + PERIOD * 5u64).as_ticks())
        );
    }

    type ReachF = impl TimerTuple;

    /// A set that named an executor with `with_executor` reaches it from
    /// a timer closure through `LocalExecutor::borrow`, and a cell of the
    /// group it joined through `LocalStorage`.
    #[test_case]
    #[define_opaque(ReachF)]
    fn a_closure_reaches_the_group_of_the_set() {
        use crate::local::{ConstLocalCell, LocalExecutor, LocalStorage, StorageGroup};
        use crate::task::EventHandlerExecutor;

        #[derive(Copy, Clone, Debug, PartialEq, Eq)]
        struct Tag(u32);
        const RAISED: Events = 1 << 3;

        static SEEN: AtomicU32 = AtomicU32::new(0);
        static TAG: ConstLocalCell<Tag> = ConstLocalCell::new(Tag(42));
        static EXECUTOR: EventHandlerExecutor<PRIO> = EventHandlerExecutor::new();
        static GROUP: StorageGroup<PRIO> = StorageGroup::new();
        static SET: TimerSet<PRIO, ReachF> = TimerSet::new();

        let group = GROUP.init().with_const_local(&TAG).build();
        let executor = EXECUTOR.init().build();
        let (timer,) = SET
            .init()
            .share_storage_with(group)
            .with_executor(&executor)
            .attach((|_| {
                SEEN.store(LocalStorage::get::<Tag>().unwrap().0, Ordering::SeqCst);
                LocalExecutor::borrow().send_events(RAISED);
                None
            },));

        timer.arm(Instant::now() + PERIOD);
        khal::pump();
        khal::advance(PERIOD.as_ticks());
        khal::pump();

        assert_eq!(SEEN.load(Ordering::SeqCst), 42);
        assert_eq!(executor.event_handler().consume_events(RAISED), RAISED);
    }
}
