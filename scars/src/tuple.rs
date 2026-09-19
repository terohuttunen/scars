//! Driver for trait impls over every tuple arity.
//!
//! [`for_each_arity!`] invokes an impl macro once per prefix of an
//! `index type` list, so a trait implemented for `(F0,)` through
//! `(F0, …, Fn)` is written as one impl macro and one driver call. Each
//! invocation starts with the rustdoc attributes for that arity's tuple
//! impl: `fake_variadic` on the 1-tuple, which rustdoc renders as the
//! impl for every arity, and `hidden` on the others. `fake_variadic`
//! needs the `rustdoc_internals` feature, which `lib.rs` enables under
//! `cfg(doc)` alone, so the attribute is gated the same way.

/// Invoke `$m!([attrs] 0 F, …, i Fi)` for each `i` in the list.
///
/// The impl macro takes `[$(#[$attr:meta])*]` first and places the
/// attributes on its impl of the trait that varies by arity alone.
/// Impls that also vary by index are documented on their trait and
/// hidden, since `fake_variadic` states one impl per arity. rustdoc
/// renders the 1-tuple's type name with subscripts, `(F₁, F₂, …, Fₙ)`,
/// so the first name in the list carries no index.
macro_rules! for_each_arity {
    ($m:ident; $idx:tt $F:ident $(, $rest_idx:tt $rest:ident)*) => {
        $m!([#[cfg_attr(doc, doc(fake_variadic))]] $idx $F);
        $crate::tuple::for_each_arity!(@ $m; [$idx $F] $($rest_idx $rest),*);
    };
    (@ $m:ident; [$($done_idx:tt $done:ident),+] $idx:tt $F:ident $(, $rest_idx:tt $rest:ident)*) => {
        $m!([#[doc(hidden)]] $($done_idx $done,)+ $idx $F);
        $crate::tuple::for_each_arity!(@ $m; [$($done_idx $done,)+ $idx $F] $($rest_idx $rest),*);
    };
    (@ $m:ident; [$($done_idx:tt $done:ident),+]) => {};
}

pub(crate) use for_each_arity;
