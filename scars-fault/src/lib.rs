#![no_std]
#![feature(linkage)]
#![warn(missing_docs)]

//! Fault handling for `#![no_std]` environments.
//!
//! Every [`Fault`] carries a [`FaultCode`]: a [`domain`] naming the fault
//! type and a number naming the fault within it. `#[derive(Fault)]` takes
//! the domain from `#[fault(domain = ...)]` and an enum variant's number
//! from its discriminant.
//!
//! Formatting backends, picked by feature:
//!
//! - `defmt` (default for embedded targets): the [`Fault`] trait carries a
//!   dyn-safe `defmt_format` shim because `defmt::Format` itself isn't
//!   dyn-compatible. The default `_fault_handler` uses `defmt::error!` /
//!   `defmt::panic!`.
//! - `display` (used by the test khal): the [`Fault`] trait requires
//!   `core::fmt::Display`. The default handler `panic!`s.
//! - `codes`: a fault carries its code and no message. With `defmt` or
//!   `display` a fault formats as its code; alone, faults do not format
//!   and [`FaultContext`] frames carry no formatting either.
//!
//! `defmt` and `display` are mutually exclusive, and a build enables at
//! least one of the three. A fault formats as `[<code>] <message>`, and
//! under `codes` as `[<code>]`.
//!
//! Faults are raised with the [`fault!`] macro, which forwards the value to
//! the registered handler. The handler is replaceable via [`fault_handler`].

#[cfg(all(feature = "defmt", feature = "display"))]
compile_error!("scars-fault: features `defmt` and `display` are mutually exclusive");

#[cfg(not(any(feature = "defmt", feature = "display", feature = "codes")))]
compile_error!("scars-fault: enable one of features `defmt`, `display` or `codes`");

// `#[derive(Fault)]` names its paths through `::scars_fault`.
extern crate self as scars_fault;

pub use scars_fault_macros::{Fault, FaultContext, fault, fault_handler};

#[cfg(feature = "defmt")]
#[doc(hidden)]
pub use defmt as __defmt;

/// The identity of a fault: a [`domain`] naming the fault type and a
/// number naming the fault within it.
///
/// [`to_bits`](FaultCode::to_bits) packs the domain into bits 0 to 7 and
/// the number into bits 8 to 23. The domain is never 0, so the low byte of
/// the packed code is never 0: a host that keeps the low 8 bits of an exit
/// status reads the domain.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FaultCode(u32);

impl FaultCode {
    /// The code of fault `number` in `domain`. Panics on domain 0, which
    /// a const context reports at compile time.
    pub const fn new(domain: u8, number: u16) -> FaultCode {
        assert!(domain != 0, "fault domain 0 is invalid");
        FaultCode((number as u32) << 8 | domain as u32)
    }

    /// The fault type's domain.
    pub const fn domain(self) -> u8 {
        self.0 as u8
    }

    /// The fault's number within its domain.
    pub const fn number(self) -> u16 {
        (self.0 >> 8) as u16
    }

    /// The code packed into 24 bits: the domain in bits 0 to 7, the number
    /// in bits 8 to 23.
    pub const fn to_bits(self) -> u32 {
        self.0
    }

    /// The code [`to_bits`](FaultCode::to_bits) packed into `bits`, or
    /// `None` when `bits` holds domain 0 or sets a bit above bit 23.
    pub const fn from_bits(bits: u32) -> Option<FaultCode> {
        if bits as u8 == 0 || bits >> 24 != 0 {
            None
        } else {
            Some(FaultCode(bits))
        }
    }

    /// The exit code that reports this fault through
    /// `CoreController::on_exit`: the packed code, never 0.
    pub const fn exit_code(self) -> i32 {
        self.0 as i32
    }
}

/// Formats as `<domain>.<number>`, in decimal.
impl core::fmt::Display for FaultCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{}", self.domain(), self.number())
    }
}

impl core::fmt::Debug for FaultCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(self, f)
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for FaultCode {
    fn format(&self, fmt: defmt::Formatter<'_>) {
        defmt::write!(fmt, "{=u8}.{=u16}", self.domain(), self.number())
    }
}

/// The fault domains. A domain names one fault type and owns the numbers
/// of its faults; a number once assigned stays with its fault. Domain 0
/// is invalid, and domain 1 is unassigned: exit status 1 reports a
/// failure that carries no fault code.
pub mod domain {
    /// `scars::fault::KernelPanic`.
    pub const KERNEL_PANIC: u8 = 2;
    /// `scars::fault::RuntimeError`.
    pub const RUNTIME_ERROR: u8 = 3;
    /// A Cortex-M fault exception, numbered by its exception number.
    pub const CORTEX_M_EXCEPTION: u8 = 4;
    /// A RISC-V exception, numbered by its `mcause` exception code.
    pub const RISCV_EXCEPTION: u8 = 5;
    /// `scars_khal::clock::ClockError`.
    pub const CLOCK: u8 = 6;
    /// The simulator khal's faults.
    pub const SIMULATOR: u8 = 7;
    /// The test khal's faults.
    pub const TEST_HARNESS: u8 = 8;
    /// A Rust panic, [`Panic`](crate::Panic).
    pub const PANIC: u8 = 9;
    /// The first of the application's domains, `0x80` to `0xFF`.
    pub const APPLICATION: u8 = 0x80;
}

/// The number a `#[derive(Fault)]` enum variant's discriminant gives its
/// code. Panics on a discriminant outside `u16`, at compile time in the
/// derive's constants.
#[doc(hidden)]
pub const fn __fault_number(discriminant: i128) -> u16 {
    assert!(
        discriminant >= 0 && discriminant <= u16::MAX as i128,
        "fault number outside u16"
    );
    discriminant as u16
}

/// A trait for faults — errors that cannot be recovered from.
///
/// Implemented through `#[derive(Fault)]`. Under `defmt`, the derive also
/// emits a `defmt::Format` impl plus a `defmt_format` method used by
/// `dyn Fault`. Under `display`, it emits `core::fmt::Display`.
#[cfg(feature = "defmt")]
pub trait Fault {
    /// The fault's code.
    fn code(&self) -> FaultCode;

    /// Format this fault into the given `defmt::Formatter`.
    ///
    /// Implemented automatically by `#[derive(Fault)]`.
    fn defmt_format(&self, fmt: defmt::Formatter<'_>);
}

/// A trait for faults — errors that cannot be recovered from.
#[cfg(feature = "display")]
pub trait Fault: core::fmt::Debug + core::fmt::Display {
    /// The fault's code.
    fn code(&self) -> FaultCode;
}

/// A trait for faults — errors that cannot be recovered from.
#[cfg(not(any(feature = "defmt", feature = "display")))]
pub trait Fault {
    /// The fault's code.
    fn code(&self) -> FaultCode;
}

/// A contextual frame attached to a propagating fault.
///
/// Where [`Fault`] names *what* went wrong (the leaf), `FaultContext`
/// describes *where and under what conditions* the fault was observed:
/// the running thread, the active interrupt, captured registers, a
/// backtrace, etc. Each layer in the propagation pipeline (kernel,
/// KHAL) can prepend a context node before forwarding.
///
/// Implemented through `#[derive(FaultContext)]`, which uses the same
/// `#[fault("...")]` format-string attribute as `#[derive(Fault)]`.
#[cfg(feature = "defmt")]
pub trait FaultContext {
    /// Format this context frame into the given `defmt::Formatter`.
    fn defmt_format(&self, fmt: defmt::Formatter<'_>);
}

/// A contextual frame attached to a propagating fault.
#[cfg(feature = "display")]
pub trait FaultContext: core::fmt::Debug + core::fmt::Display {}

/// A contextual frame attached to a propagating fault.
#[cfg(not(any(feature = "defmt", feature = "display")))]
pub trait FaultContext {}

#[cfg(feature = "defmt")]
impl defmt::Format for dyn Fault + '_ {
    fn format(&self, fmt: defmt::Formatter<'_>) {
        self.defmt_format(fmt)
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for dyn FaultContext + '_ {
    fn format(&self, fmt: defmt::Formatter<'_>) {
        self.defmt_format(fmt)
    }
}

/// A node in the singly-linked chain of `FaultContext` frames carried
/// by a [`FaultInfo`]. Built on the stack of the propagating call
/// chain — no allocation.
pub struct FaultContextNode<'a> {
    /// The contextual frame at this node.
    pub frame: &'a dyn FaultContext,
    /// The next (deeper) node in the chain, or `None` at the tail.
    pub next: Option<&'a FaultContextNode<'a>>,
}

/// Information about a fault: the value itself, the capture location,
/// and the context chain accumulated as the fault propagates.
pub struct FaultInfo<'a> {
    /// The fault that occurred.
    pub error: &'a dyn Fault,
    /// Source location where the fault was raised.
    pub location: Option<&'a core::panic::Location<'a>>,
    /// Innermost context node, or `None` if no context has been
    /// attached yet.
    pub context: Option<&'a FaultContextNode<'a>>,
}

impl<'a> FaultInfo<'a> {
    /// Borrow `self` and return a new `FaultInfo` with `node` prepended
    /// to the context chain.
    ///
    /// Allocation-free: the caller's stack frame owns `node`. The
    /// returned `FaultInfo` borrows from the same scope and from
    /// `node`, so it must be passed onward (e.g. handed to the next
    /// layer in the propagation pipeline) within that frame's
    /// lifetime.
    pub fn with_context<'b>(&'b self, node: &'b FaultContextNode<'b>) -> FaultInfo<'b>
    where
        'a: 'b,
    {
        FaultInfo {
            error: self.error,
            location: self.location,
            context: Some(node),
        }
    }

    /// Iterate the context chain from innermost to outermost frame.
    pub fn context_iter(&self) -> FaultContextIter<'_> {
        FaultContextIter { next: self.context }
    }
}

/// Iterator over the [`FaultContext`] chain in a [`FaultInfo`].
pub struct FaultContextIter<'a> {
    next: Option<&'a FaultContextNode<'a>>,
}

impl<'a> Iterator for FaultContextIter<'a> {
    type Item = &'a dyn FaultContext;

    fn next(&mut self) -> Option<Self::Item> {
        let node = self.next?;
        self.next = node.next;
        Some(node.frame)
    }
}

/// The default fault handler.
///
/// Replaced when a user defines `#[fault_handler]`.
#[cfg(feature = "defmt")]
#[linkage = "weak"]
#[unsafe(no_mangle)]
pub unsafe fn _fault_handler(info: &FaultInfo) -> ! {
    if let Some(location) = info.location {
        defmt::error!(
            "Fault at {}:{}: {}",
            location.file(),
            location.line(),
            info.error
        );
    } else {
        defmt::error!("Fault: {}", info.error);
    }
    for (i, frame) in info.context_iter().enumerate() {
        defmt::error!("  {}: {}", i + 1, frame);
    }
    defmt::panic!()
}

/// The default fault handler.
///
/// Walks `info.context` only under the `defmt` backend (where
/// `defmt::error!` is available without an allocator). The display
/// backend falls back to a single `panic!` on the leaf fault — the
/// kernel-installed handler is expected to walk the chain itself
/// before terminating.
#[cfg(feature = "display")]
#[linkage = "weak"]
#[unsafe(no_mangle)]
pub unsafe fn _fault_handler(info: &FaultInfo) -> ! {
    if let Some(location) = info.location {
        panic!("Fault at {}: {}", location, info.error);
    } else {
        panic!("Fault: {}", info.error);
    }
}

/// The default fault handler.
///
/// Without an output backend nothing reports the fault: the handler
/// panics with no message.
#[cfg(not(any(feature = "defmt", feature = "display")))]
#[linkage = "weak"]
#[unsafe(no_mangle)]
pub unsafe fn _fault_handler(_info: &FaultInfo) -> ! {
    panic!()
}

/// Dispatches a fault to the registered handler.
///
/// # Safety
///
/// Calls into an external `_fault_handler` symbol provided either by the
/// `#[fault_handler]`-marked function or the weak default above.
#[track_caller]
pub fn handle_fault(error: &dyn Fault) -> ! {
    let info = FaultInfo {
        error,
        location: Some(core::panic::Location::caller()),
        context: None,
    };
    unsafe { _fault_handler(&info) }
}

/// A Rust panic: a failed assertion, an `unwrap` of `None` or `Err`, an
/// index out of bounds, an arithmetic overflow or a division by zero,
/// among others. The fault carries the panic's location and no message.
#[derive(Fault)]
#[fault(domain = domain::PANIC, number = 1)]
#[fault("Panic")]
pub struct Panic;

/// Dispatches a [`Panic`] at `location` to the registered handler. A
/// panic handler calls it, or a hosted target's panic hook. The weak
/// default handlers panic, so a panic handler that calls it with no
/// `#[fault_handler]` function linked enters itself again.
pub fn handle_panic(location: Option<&core::panic::Location<'_>>) -> ! {
    let info = FaultInfo {
        error: &Panic,
        location,
        context: None,
    };
    // SAFETY: `_fault_handler` resolves to the `#[fault_handler]` function
    // or the weak default, both of the signature declared here.
    unsafe { _fault_handler(&info) }
}
