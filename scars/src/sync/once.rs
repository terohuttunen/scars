use crate::sync::atomic::{AtomicU8, Ordering};

const UNSTARTED: u8 = 0;
const STARTED: u8 = 1;
const COMPLETED: u8 = 2;

#[derive(Debug)]
pub struct Once {
    state: AtomicU8,
}

impl Once {
    pub const fn new() -> Once {
        Once {
            state: AtomicU8::new(UNSTARTED),
        }
    }

    /// Run `f` if no other call has claimed this `Once`, and report
    /// whether this call ran it.
    ///
    /// A `false` return does not mean initialization has finished:
    /// another context may still be inside `f`. Unlike
    /// `std::sync::Once`, a losing caller returns immediately rather
    /// than waiting — waiting would deadlock a caller that preempted
    /// the one running `f`. Pair with [`is_completed`](Self::is_completed)
    /// to find out whether the initialized state is readable.
    #[must_use = "a false return does not mean initialization completed; check is_completed()"]
    pub fn call_once<F: FnOnce()>(&self, f: F) -> bool {
        if let Ok(_) =
            self.state
                .compare_exchange(UNSTARTED, STARTED, Ordering::AcqRel, Ordering::Acquire)
        {
            f();
            self.state.store(COMPLETED, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Whether `f` has run to completion. Acquires against the
    /// [`call_once`](Self::call_once) that ran it, so a `true` return
    /// makes that call's writes visible.
    pub fn is_completed(&self) -> bool {
        self.state.load(Ordering::Acquire) == COMPLETED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    #[test_case]
    fn first_caller_runs_f() {
        let once = Once::new();
        assert!(!once.is_completed());
        assert!(once.call_once(|| {}));
        assert!(once.is_completed());
    }

    #[test_case]
    fn later_callers_do_not_rerun_f() {
        let once = Once::new();
        let runs = Cell::new(0u32);
        assert!(once.call_once(|| runs.set(runs.get() + 1)));
        assert!(!once.call_once(|| runs.set(runs.get() + 1)));
        assert_eq!(runs.get(), 1);
    }

    /// A call made while `f` is still running loses and returns
    /// immediately, and the state is not yet readable.
    #[test_case]
    fn reentrant_call_loses_and_is_not_completed() {
        let once = Once::new();
        let inner_ran = Cell::new(false);
        let inner_won = Cell::new(true);
        let seen_completed = Cell::new(true);

        assert!(once.call_once(|| {
            inner_won.set(once.call_once(|| inner_ran.set(true)));
            seen_completed.set(once.is_completed());
        }));

        assert!(!inner_won.get());
        assert!(!inner_ran.get());
        assert!(!seen_completed.get());
        assert!(once.is_completed());
    }
}
