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
//! A timer is armed and cancelled through its [`Timer`] handle, from any
//! context on `CORE`. The handle writes the timer's slot under the
//! interrupt lock and raises the handler, which applies it on its next
//! pass: a deadline already passed runs the closure on that pass. A
//! write made while the timer's closure runs stands over the deadline
//! the closure returns.
//!
//! Closures run in the handler's interrupt context at `PRIO`, mutually
//! exclusive with each other and with the set's own bookkeeping, and may
//! not block.
//!
//! ```rust,ignore
//! type TimersF = impl TimerTuple;
//! static TIMERS: TimerSet<{ Priority::interrupt(1) }, TimersF> = TimerSet::new();
//!
//! #[scars::init]
//! #[define_opaque(TimersF)]
//! fn init() {
//!     let (blink, sample) = TIMERS.init((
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
use crate::priority::Priority;
use crate::sync::InterruptLock;
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::time::Instant;
use crate::tuple::for_each_arity;
use core::cell::{SyncUnsafeCell, UnsafeCell};
use core::mem::MaybeUninit;
use core::pin::Pin;

/// Event the kernel timer sends to the set's handler when the earliest
/// deadline elapses.
const EXPIRED: Events = 1 << 0;

/// Event a [`Timer`] sends to the set's handler after writing its slot.
const RECONFIGURED: Events = 1 << 1;

/// A closure run by the set's handler when its timer expires, with the
/// deadline that expired. Returns the next deadline, or `None` to leave
/// the timer disarmed.
pub trait TimerFn: FnMut(Instant) -> Option<Instant> + Send + 'static {}

impl<F: FnMut(Instant) -> Option<Instant> + Send + 'static> TimerFn for F {}

/// A tuple of closures, `(F0,)` through `(F0, …, F11)`, one timer each.
pub trait TimerTuple: Send + 'static {
    /// One [`TimerState`] per element, in tuple order.
    type States: AsRef<[TimerState]> + 'static;

    /// The states with every timer disarmed.
    const INIT: Self::States;

    /// One [`Timer`] per element, in tuple order.
    type Timers;

    /// The handles, with `timer(index)` producing element `index`'s.
    fn timers(timer: &dyn Fn(usize) -> Timer) -> Self::Timers;

    /// Run the closure of element `index`, which is below the arity,
    /// with the deadline that expired.
    fn run(&mut self, index: usize, deadline: Instant) -> Option<Instant>;
}

/// The state of one timer.
///
/// `Idle` to `Armed` by [`Timer::arm`]; `Armed` or `Running` to `Idle`
/// by [`Timer::cancel`]; `Armed` to `Running` by the handler's pass at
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
    /// Written by the [`Timer`] handle from any context on the set's
    /// core, and by the set's handler at expiry and after the closure;
    /// all under the interrupt lock.
    slot: LockedCell<Slot, InterruptLock>,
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

/// The kernel resources of a set: its handler and its kernel timer, with
/// the closures and slots in the generic [`TimerSet`].
struct RawTimerSet {
    /// The set's handler, running `dispatch`. [`TimerSet::init`] installs
    /// the set as its argument through the one `&mut` ever formed; the
    /// [`Timer`] handles and `dispatch` hold shared references from then
    /// on.
    handler: SyncUnsafeCell<RawEventHandler>,
    /// Claimed by [`TimerSet::init`]; a second call panics. `Relaxed`
    /// suffices: a losing caller reads nothing the winner wrote.
    initialized: AtomicBool,
    /// The kernel timer, armed by `dispatch` alone for the earliest
    /// deadline in the set.
    event_timer: EventTimer,
}

impl RawTimerSet {
    const fn new(priority: Priority, core: CoreId, handler_fn: fn(*mut ())) -> RawTimerSet {
        RawTimerSet {
            handler: SyncUnsafeCell::new(RawEventHandler::new(priority, core, handler_fn)),
            initialized: AtomicBool::new(false),
            event_timer: EventTimer::new(),
        }
    }

    fn handler(&'static self) -> &'static RawEventHandler {
        // SAFETY: the one `&mut` is formed and dropped inside `init`;
        // every other access is shared.
        unsafe { &*self.handler.get() }
    }

    /// One pass of the set's handler: for every expired timer, run its
    /// closure through `run` and write the returned deadline into the
    /// slot; then arm the kernel timer for the earliest deadline left in
    /// `states`. O(n) in the set's timers. The interrupt lock is held
    /// per slot for a constant-time step; the closures, the clock read
    /// and the kernel re-arm run with interrupts enabled.
    ///
    /// A slot written by a [`Timer`] while this pass runs, by an
    /// interrupt above the handler's priority, raised the handler
    /// again, so the next pass reads it.
    fn dispatch(
        &'static self,
        states: &'static [TimerState],
        run: &mut dyn FnMut(usize, Instant) -> Option<Instant>,
    ) {
        let handler = self.handler();
        handler.consume_events(EXPIRED | RECONFIGURED);

        let now = Instant::now();
        let mut earliest: Option<Instant> = None;
        for (index, state) in states.iter().enumerate() {
            // Under the interrupt lock against the handle's writes: an
            // expired timer moves to `Running` in the step that decides
            // to run it, so a later `arm` or `cancel` is told apart from
            // the closure's result.
            let fired = InterruptLock::with(|ikey| match state.slot.get(ikey) {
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

            InterruptLock::with(|ikey| {
                if let Slot::Running = state.slot.get(ikey) {
                    state.slot.set(ikey, next.map_or(Slot::Idle, Slot::Armed));
                }
                if let Slot::Armed(deadline) = state.slot.get(ikey) {
                    earliest = earlier(earliest, deadline);
                }
            });
        }

        let event_timer = Pin::static_ref(&self.event_timer);
        match earliest {
            Some(deadline) => event_timer.arm(deadline, handler.sender(), EXPIRED),
            None => event_timer.cancel(),
        }
    }
}

/// A set of timers, one per element of `Fns`, sharing one kernel timer
/// and one event handler at `PRIO` on `CORE`. `PRIO` must be an
/// interrupt priority; asserted by `new`.
pub struct TimerSet<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId = { CoreId::DEFAULT }>
{
    raw: RawTimerSet,
    states: Fns::States,
    /// Written by [`init`](Self::init) before the handler is attached;
    /// read and run by the handler alone from then on.
    fns: UnsafeCell<MaybeUninit<Fns>>,
}

impl<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId> TimerSet<PRIO, Fns, CORE> {
    pub const fn new() -> TimerSet<PRIO, Fns, CORE> {
        assert!(
            PRIO.is_interrupt(),
            "Timer set priority must be an interrupt priority"
        );
        TimerSet {
            raw: RawTimerSet::new(PRIO, CORE, dispatch::<PRIO, Fns, CORE>),
            states: Fns::INIT,
            fns: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// Install `fns` and the set as the handler's argument, and return
    /// the handles in tuple order. Panics on a second call.
    pub fn init(&'static self, fns: Fns) -> Fns::Timers {
        if self.raw.initialized.swap(true, Ordering::Relaxed) {
            panic!("TimerSet initialized twice");
        }
        // SAFETY: `initialized` admits one caller, and the handler, the
        // only reader, cannot run before its argument is installed and a
        // handle raises it.
        unsafe { (*self.fns.get()).write(fns) };
        // SAFETY: `initialized` admits one caller, and no reference to
        // the handler exists yet: the handles made below carry the first
        // shared ones, and the kernel reaches the handler through those
        // alone. `dispatch::<PRIO, Fns, CORE>` casts the pointer back to
        // `Self`, and `self` is `'static`.
        let handler = unsafe { &mut *self.raw.handler.get() };
        unsafe { handler.set_arg(self as *const Self as *mut ()) };
        let handler: &'static RawEventHandler = handler;

        Fns::timers(&|index| Timer {
            handler,
            state: &self.states.as_ref()[index],
        })
    }
}

// SAFETY: `fns` is written by `init` before the handler can run and
// touched by the handler alone after; the slots are locked cells; the
// handler is shared after the `&mut` in `init` is dropped; the rest are
// atomics and `Sync` kernel objects.
unsafe impl<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId> Sync
    for TimerSet<PRIO, Fns, CORE>
{
}

/// Handler body: a [`RawTimerSet::dispatch`] pass over the set's slots,
/// running closures from `fns`.
fn dispatch<const PRIO: Priority, Fns: TimerTuple, const CORE: CoreId>(set_ptr: *mut ()) {
    // SAFETY: `set_ptr` is the `&'static TimerSet<PRIO, Fns, CORE>` that
    // `init` attached.
    let set = unsafe { &*(set_ptr as *const TimerSet<PRIO, Fns, CORE>) };
    set.raw
        .dispatch(set.states.as_ref(), &mut |index, deadline| {
            // SAFETY: `init` wrote the closures before attaching the handler,
            // and the handler is the only context that reaches them: it is
            // mutually exclusive with itself.
            let fns = unsafe { (*set.fns.get()).assume_init_mut() };
            fns.run(index, deadline)
        });
}

/// Handle to one timer of a [`TimerSet`]. `Copy`; usable from any
/// context on the set's core. Every method raises
/// [`RuntimeError::WrongCore`](crate::kernel::RuntimeError::WrongCore) on
/// another core.
#[derive(Copy, Clone)]
pub struct Timer {
    /// The set's handler, raised by every write; its `core` is the
    /// timer's.
    handler: &'static RawEventHandler,
    state: &'static TimerState,
}

impl Timer {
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
        match InterruptLock::with(|ikey| self.state.slot.get(ikey)) {
            Slot::Armed(deadline) => Some(deadline),
            Slot::Idle | Slot::Running => None,
        }
    }

    /// Write `slot` under the interrupt lock and raise the handler to
    /// apply it. One copy, shared by `arm` and `cancel`.
    #[inline(never)]
    fn set(self, slot: Slot) {
        hal::check_core(self.handler.core);
        InterruptLock::with(|ikey| self.state.slot.set(ikey, slot));
        self.handler.send_events(RECONFIGURED);
    }
}

/// The type of one handle, for the `Timers` tuple.
macro_rules! timer_ty {
    ($F:ident) => {
        Timer
    };
}

/// `TimerTuple` for one tuple arity. The attributes go on the impl, see
/// [`for_each_arity!`].
macro_rules! impl_timer_tuple {
    ([$(#[$attr:meta])*] $($idx:tt $F:ident),+) => {
        $(#[$attr])*
        impl<$($F: TimerFn),+> TimerTuple for ($($F,)+) {
            type States = [TimerState; [$($idx),+].len()];

            const INIT: Self::States = [const { TimerState::new() }; [$($idx),+].len()];

            type Timers = ($(timer_ty!($F),)+);

            fn timers(timer: &dyn Fn(usize) -> Timer) -> Self::Timers {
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

#[cfg(all(test, feature = "khal-test"))]
mod tests {
    use super::*;
    use crate::khal;
    use crate::sync::OnceLock;
    use crate::sync::atomic::AtomicU32;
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

        let (timer,) = SET.init((|_| {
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

        let (timer,) = SET.init((|deadline| {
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

        let (timer,) = SET.init((|deadline| {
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
        static TIMER: OnceLock<Timer, InterruptLock> = OnceLock::new();
        static SET: TimerSet<PRIO, RacedF> = TimerSet::new();

        let (timer,) = SET.init((|deadline| {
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
}
