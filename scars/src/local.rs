//! Per-context local namespace.
//!
//! Each execution context — thread, interrupt handler, event handler —
//! owns a type-keyed namespace. [`LocalStorage`] provides static-dispatch
//! access to the currently executing context's namespace; methods like
//! `LocalStorage::get::<T>()` look up `T` in the running context's
//! storage. [`LocalExecutor`] is the static-dispatch front-end for the
//! async executor of the current context, which the context's control
//! block names; storage carries data only.
//!
//! Handlers at one interrupt priority on one core may share a single
//! namespace: a storage group. A [`StorageGroup`] static is built first:
//! its builder links the group's entries, and `build` returns the
//! [`SharedStorage`] token. A builder's `share_storage_with` joins the
//! group with the token: the context resolves every entry through the
//! group's list. A builder either links cells into its context's own
//! namespace with `with_local` / `with_const_local`, or joins a group,
//! never both: the storage state in its type, [`Unlinked`], [`Linked`]
//! or [`Joined`], admits one or the other. No builder links into a
//! group after `build`. Only interrupt-level contexts share; a thread's
//! namespace is its own.
//!
//! # `LocalStorage` quick reference
//!
//! | Goal                                  | API                                                |
//! | ------------------------------------- | -------------------------------------------------- |
//! | Check presence                        | [`LocalStorage::contains`]`::<T>()`                |
//! | Read a `Copy` value                   | [`LocalStorage::get`]`::<T>()`                     |
//! | Write (drop old)                      | [`LocalStorage::set`]`::<T>(val)`                  |
//! | Write and return the old value        | [`LocalStorage::replace`]`::<T>(val)`              |
//! | Borrow briefly in a closure (`&T`)    | [`LocalStorage::with`]`::<T, _>(\|t\| ...)`        |
//! | Mutate briefly in a closure (`&mut T`)| [`LocalStorage::with_mut`]`::<T, _>(\|t\| ...)`    |
//! | RAII shared borrow (`&T`)             | [`LocalStorage::borrow`]`::<T>()`                  |
//! | RAII exclusive borrow (`&mut T`)      | [`LocalStorage::borrow_mut`]`::<T>()`              |
//! | Raw pointer (deref is `unsafe`)       | [`LocalStorage::as_ptr`]`::<T>()`                  |
//! | Install with a runtime value          | [`LocalStorage::put_init`]`(&CELL, val)`           |
//! | Install with a lazy init closure      | [`LocalStorage::put_init_with`]`(&CELL, \|\| ...)` |
//! | Install a const-initialized cell      | [`LocalStorage::put_take`]`(&CELL)`                |
//! | Link a previously-taken cell          | [`LocalStorage::put`]`(handle)`                    |
//! | Take a cell out (move to other slot)  | [`LocalStorage::remove`]`::<T>()`                  |
//! | Run a [`Publish`] source              | [`LocalStorage::publish`]`(&SRC)`                  |
//!
//! All access methods return `None` / `Err` if no entry of type `T` is
//! present. A borrowing access that conflicts with a live borrow of the
//! same `T` raises `RuntimeError::BorrowConflict` (see *Mutability*).
//!
//! # Cell lifecycle
//!
//! Cells ([`LocalCell<T>`] / [`ConstLocalCell<T>`]) are first
//! *initialized* (or *taken*), yielding a move-only [`LocalHandle<T>`]
//! that represents exclusive ownership of an initialized-but-unlinked
//! cell. The handle can be passed to [`LocalStorage::put`] to link the
//! cell, and recovered later via [`LocalStorage::remove`]. The same
//! handle can then be put into a different namespace — cells move
//! between contexts over time.
//!
//! For the common one-shot pattern, [`LocalStorage::put_init`] /
//! [`LocalStorage::put_take`] hide the intermediate handle.
//!
//! # Mutability
//!
//! Each entry carries a borrow flag that admits any number of shared
//! borrows or one exclusive borrow. Two safe disciplines hand out
//! `&T` / `&mut T` under that flag:
//!
//! - **Closure-scoped** — [`LocalStorage::with`] / [`LocalStorage::with_mut`]
//!   take a closure and hold the borrow while it runs:
//!
//!   ```ignore
//!   LocalStorage::with_mut::<u32, _>(|c| *c += 1);
//!   ```
//!
//! - **RAII-scoped** — [`LocalStorage::borrow`] / [`LocalStorage::borrow_mut`]
//!   return a guard ([`LocalRef`] / [`LocalRefMut`]) that derefs to
//!   `&T` / `&mut T` and holds the borrow until dropped. Use this when
//!   the borrow needs to span multiple statements that don't fit nicely
//!   inside one closure:
//!
//!   ```ignore
//!   let mut c = LocalStorage::borrow_mut::<u32>().unwrap();
//!   *c += 1;
//!   *c *= 2;
//!   // c dropped here, borrow released
//!   ```
//!
//! Shared borrows of one `T` nest freely. An exclusive borrow of a `T` that
//! is borrowed, or a shared borrow of a `T` that is exclusively borrowed,
//! raises `RuntimeError::BorrowConflict`. [`LocalStorage::remove`] takes an
//! exclusive borrow and raises it likewise; [`LocalStorage::put`] of a type
//! that is present raises `RuntimeError::LocalStorageDuplicate` whether or
//! not the entry is borrowed.
//!
//! For `Copy` types, [`LocalStorage::get`] returns the value by copy
//! under a shared borrow, and [`LocalStorage::set`] /
//! [`LocalStorage::replace`] write a new value under an exclusive
//! borrow (`set` drops the old; `replace` returns it).
//!
//! For cases that genuinely need a `&'static T` outliving the call,
//! [`LocalStorage::as_ptr`] returns `Option<*mut T>` without consulting
//! the borrow flag. Obtaining the pointer is safe; dereferencing it is
//! `unsafe` and the caller must guarantee no aliasing for the lifetime
//! of any reference produced, including against the borrows the safe
//! disciplines hand out.
//!
//! # Publishing
//!
//! Higher-level setup uses [`Publish`]: a `'static` source describes
//! how to install one or more cells via [`Publish::try_publish_to`],
//! and callers run it through [`LocalStorage::publish`] /
//! [`LocalStorage::try_publish`]. See the [`publish`] submodule for
//! the writer-side contract and idiomatic patterns.

mod borrow;
mod cell;
mod executor;
mod list;
pub mod publish;
mod storage;

pub use borrow::{LocalRef, LocalRefMut};
pub use cell::{ConstLocalCell, LocalCell, LocalHandle};
pub use executor::{LocalExecutor, LocalExecutorHandle};
pub use publish::{Publish, PublishCtx, PublishError};
pub use storage::{
    Joined, Linked, LocalStorage, OwnStorage, SharedStorage, StorageGroup, StorageGroupBuilder,
    Unlinked,
};
