//! Future combinators for the built-in executor.
//!
//! A combinator polls its children with the parent task's [`Context`], so
//! every child wakes the one task. A task wake is idempotent
//! (`RawExecutor::resume_task`) and sleep deadlines merge per task
//! (`RawExecutor::task_sleep_until`), so a child may re-queue the task or
//! register a deadline while another child has done the same. A dropped
//! child, such as the losing arm of [`select`], may leave the task queued
//! for one further poll, or a sleep deadline that polls it once more when
//! reached; the poll that completes the task unlinks it from the sleep
//! queue.
//!
//! `join!` and `select!` cover arity 2 and 3; [`join`], [`join3`],
//! [`select`] and [`select3`] are the explicit forms.

use crate::task::sleep::Sleep;
use crate::time::{Duration, Instant};
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Output of [`select`]: the branch that finished first.
pub enum Either<A, B> {
    First(A),
    Second(B),
}

/// Output of [`select3`]: the branch that finished first.
pub enum Either3<A, B, C> {
    First(A),
    Second(B),
    Third(C),
}

/// Error of [`timeout`] and [`with_deadline`]: the deadline passed before
/// the future completed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Elapsed;

// ----- join -----------------------------------------------------------------

/// Future returned by [`join`].
#[pin_project::pin_project]
pub struct Join<A: Future, B: Future> {
    #[pin]
    a: A,
    a_out: Option<A::Output>,
    #[pin]
    b: B,
    b_out: Option<B::Output>,
}

/// Poll both futures each cycle; complete once both have, with both
/// outputs.
pub fn join<A: Future, B: Future>(a: A, b: B) -> Join<A, B> {
    Join {
        a,
        a_out: None,
        b,
        b_out: None,
    }
}

impl<A: Future, B: Future> Future for Join<A, B> {
    type Output = (A::Output, B::Output);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        if this.a_out.is_none() {
            if let Poll::Ready(v) = this.a.poll(cx) {
                *this.a_out = Some(v);
            }
        }
        if this.b_out.is_none() {
            if let Poll::Ready(v) = this.b.poll(cx) {
                *this.b_out = Some(v);
            }
        }
        match (this.a_out.take(), this.b_out.take()) {
            (Some(a), Some(b)) => Poll::Ready((a, b)),
            (a, b) => {
                *this.a_out = a;
                *this.b_out = b;
                Poll::Pending
            }
        }
    }
}

/// Future returned by [`join3`].
#[pin_project::pin_project]
pub struct Join3<A: Future, B: Future, C: Future> {
    #[pin]
    a: A,
    a_out: Option<A::Output>,
    #[pin]
    b: B,
    b_out: Option<B::Output>,
    #[pin]
    c: C,
    c_out: Option<C::Output>,
}

/// [`join`] over three futures.
pub fn join3<A: Future, B: Future, C: Future>(a: A, b: B, c: C) -> Join3<A, B, C> {
    Join3 {
        a,
        a_out: None,
        b,
        b_out: None,
        c,
        c_out: None,
    }
}

impl<A: Future, B: Future, C: Future> Future for Join3<A, B, C> {
    type Output = (A::Output, B::Output, C::Output);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        if this.a_out.is_none() {
            if let Poll::Ready(v) = this.a.poll(cx) {
                *this.a_out = Some(v);
            }
        }
        if this.b_out.is_none() {
            if let Poll::Ready(v) = this.b.poll(cx) {
                *this.b_out = Some(v);
            }
        }
        if this.c_out.is_none() {
            if let Poll::Ready(v) = this.c.poll(cx) {
                *this.c_out = Some(v);
            }
        }
        match (this.a_out.take(), this.b_out.take(), this.c_out.take()) {
            (Some(a), Some(b), Some(c)) => Poll::Ready((a, b, c)),
            (a, b, c) => {
                *this.a_out = a;
                *this.b_out = b;
                *this.c_out = c;
                Poll::Pending
            }
        }
    }
}

// ----- select ---------------------------------------------------------------

/// Future returned by [`select`].
#[pin_project::pin_project]
pub struct Select<A: Future, B: Future> {
    #[pin]
    a: A,
    #[pin]
    b: B,
}

/// Poll both futures each cycle; complete with the first to finish. The
/// other is dropped with the `Select`.
pub fn select<A: Future, B: Future>(a: A, b: B) -> Select<A, B> {
    Select { a, b }
}

impl<A: Future, B: Future> Future for Select<A, B> {
    type Output = Either<A::Output, B::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        if let Poll::Ready(v) = this.a.poll(cx) {
            return Poll::Ready(Either::First(v));
        }
        if let Poll::Ready(v) = this.b.poll(cx) {
            return Poll::Ready(Either::Second(v));
        }
        Poll::Pending
    }
}

/// Future returned by [`select3`].
#[pin_project::pin_project]
pub struct Select3<A: Future, B: Future, C: Future> {
    #[pin]
    a: A,
    #[pin]
    b: B,
    #[pin]
    c: C,
}

/// [`select`] over three futures.
pub fn select3<A: Future, B: Future, C: Future>(a: A, b: B, c: C) -> Select3<A, B, C> {
    Select3 { a, b, c }
}

impl<A: Future, B: Future, C: Future> Future for Select3<A, B, C> {
    type Output = Either3<A::Output, B::Output, C::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        if let Poll::Ready(v) = this.a.poll(cx) {
            return Poll::Ready(Either3::First(v));
        }
        if let Poll::Ready(v) = this.b.poll(cx) {
            return Poll::Ready(Either3::Second(v));
        }
        if let Poll::Ready(v) = this.c.poll(cx) {
            return Poll::Ready(Either3::Third(v));
        }
        Poll::Pending
    }
}

// ----- timeout --------------------------------------------------------------

/// Future returned by [`timeout`] and [`with_deadline`].
#[pin_project::pin_project]
pub struct Timeout<F: Future> {
    #[pin]
    fut: F,
    #[pin]
    sleep: Sleep,
}

/// Complete with `Ok(output)` if `fut` finishes within `duration` of now,
/// else with `Err(Elapsed)`.
pub fn timeout<F: Future>(duration: Duration, fut: F) -> Timeout<F> {
    Timeout {
        fut,
        sleep: Sleep::sleep(duration),
    }
}

/// [`timeout`] bounded by the absolute `deadline`.
pub fn with_deadline<F: Future>(deadline: Instant, fut: F) -> Timeout<F> {
    Timeout {
        fut,
        sleep: Sleep::sleep_until(deadline),
    }
}

impl<F: Future> Future for Timeout<F> {
    type Output = Result<F::Output, Elapsed>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        if let Poll::Ready(v) = this.fut.poll(cx) {
            return Poll::Ready(Ok(v));
        }
        if this.sleep.poll(cx).is_ready() {
            return Poll::Ready(Err(Elapsed));
        }
        Poll::Pending
    }
}

// ----- macros ---------------------------------------------------------------

/// [`join`](crate::task::join) or [`join3`](crate::task::join3), by
/// argument count.
#[macro_export]
macro_rules! join {
    ($a:expr, $b:expr $(,)?) => {
        $crate::task::combinators::join($a, $b)
    };
    ($a:expr, $b:expr, $c:expr $(,)?) => {
        $crate::task::combinators::join3($a, $b, $c)
    };
}

/// [`select`](crate::task::select) or [`select3`](crate::task::select3),
/// by argument count.
#[macro_export]
macro_rules! select {
    ($a:expr, $b:expr $(,)?) => {
        $crate::task::combinators::select($a, $b)
    };
    ($a:expr, $b:expr, $c:expr $(,)?) => {
        $crate::task::combinators::select3($a, $b, $c)
    };
}
