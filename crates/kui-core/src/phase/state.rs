//! A window's states: app values on the UI thread that hold its locals
//! and memos. A memo is made with its state ([`StateCx::memo`]), computes
//! from it, and is freed with it.
//!
//! **Only cells are read in a phase (F-S0-2).** [`super::Rd::state`] takes
//! a [`State`], which only [`crate::state!`] implements, and `state!`
//! accepts only [`Tracked`] fields: cells, whose reads record their edges.
//! A plain field, which a phase would read untracked, does not compile,
//! and data a phase must not read sits in an [`Untracked`], which only a
//! lease or `&mut` opens.
//!
//! One escape is left, and documented: an update holds `&mut` of the
//! state, so it can swap two of its cells (`mem::swap`) or put a new cell
//! in a field. Neither marks anything, and the readers keep the edges of
//! the cells they read.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;

use super::locale::Facts;
use super::memo::{Memo, MemoKey, Memos};
use super::pool::{self, Beside, Pool};
use super::{Lease, Rd, lane};
use crate::cells::{Latest, Local, Shared, Words};
use crate::handle::{Handle, Slab};

/// A state whose every field is a cell.
///
/// Phase code reads one through [`super::Rd::state`]. Declare one with
/// [`crate::state!`]; a generic struct is refused. A hand-written impl
/// must name a hidden token, which the repository's gates report.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not declared with `state!`, so phase code cannot read it",
    note = "declare it with `kui_core::state!`: its fields must be cells, whose reads record their edges"
)]
pub trait State: Send + 'static {
    /// The token a hand-written impl must name (see the trait).
    #[doc(hidden)]
    const STATE_TOKEN: __state::StateToken;
}

/// A field a [`crate::state!`] struct may hold: a cell, or plain data no
/// phase can open.
///
/// - [`Local`], [`Latest`] and [`Shared`], whose reads record their edges;
/// - [`Memo`], made with the state ([`StateCx::memo`]), whose reads do too;
/// - [`Untracked`], read only with a lease or through `&mut`;
/// - [`Frozen`], set when the state is made and never written, read with
///   no edge;
/// - a nested `state!` struct;
/// - `[T; N]` and `Box<[T]>` of these, fixed when the state is inserted.
///   A list that changes is a `Local<Vec<_>>`: a `Vec` of cells could be
///   reordered or grown without a mark.
///
/// Sealed: only kui-core and `state!` implement it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a cell, so a phase would read it untracked",
    label = "a `state!` field must be a cell",
    note = "a state's fields are `Local`, `Latest`, `Shared`, `Untracked`, a nested `state!` struct, \
            or a fixed array or boxed slice of those; a list that changes is a `Local<Vec<_>>`"
)]
pub trait Tracked: __state::Sealed {}

/// What [`crate::state!`] names. Not API: a use outside it is a
/// hand-written impl, which the gates report.
#[doc(hidden)]
pub mod __state {
    /// The seal on [`super::Tracked`].
    pub trait Sealed {}

    /// The token [`super::State`] names.
    #[derive(Debug, Clone, Copy)]
    pub struct StateToken(());

    impl StateToken {
        /// The token.
        pub const NEW: Self = Self(());
    }

    /// A field whose elements a `#[cells(name)]` lens reaches: a fixed array
    /// or a boxed slice.
    #[diagnostic::on_unimplemented(
        message = "`#[cells(..)]` marks a fixed array or a boxed slice of cells, and `{Self}` is neither",
        label = "a field marked `#[cells(..)]`"
    )]
    pub trait Cells {
        /// What one element is.
        type Cell;

        /// Element `at`.
        ///
        /// # Panics
        ///
        /// When `at` is past the length, as indexing does.
        fn cell(&self, at: u32) -> &Self::Cell;

        /// Element `at`, to write.
        ///
        /// # Panics
        ///
        /// When `at` is past the length, as indexing does.
        fn cell_mut(&mut self, at: u32) -> &mut Self::Cell;
    }

    impl<T, const N: usize> Cells for [T; N] {
        type Cell = T;

        #[inline]
        fn cell(&self, at: u32) -> &T {
            &self[at as usize]
        }

        #[inline]
        fn cell_mut(&mut self, at: u32) -> &mut T {
            &mut self[at as usize]
        }
    }

    impl<T> Cells for Box<[T]> {
        type Cell = T;

        #[inline]
        fn cell(&self, at: u32) -> &T {
            &self[at as usize]
        }

        #[inline]
        fn cell_mut(&mut self, at: u32) -> &mut T {
            &mut self[at as usize]
        }
    }
}

macro_rules! tracked {
    ($([$($generics:tt)*] $ty:ty;)*) => {$(
        impl<$($generics)*> __state::Sealed for $ty {}
        impl<$($generics)*> Tracked for $ty {}
    )*};
}

tracked! {
    [T] Local<T>;
    [T] Memo<T>;
    [T: Words] Latest<T>;
    [T] Shared<T>;
    [T] Untracked<T>;
    [T: Plain] Frozen<T>;
    [T: Tracked, const N: usize] [T; N];
    [T: Tracked] Box<[T]>;
}

/// Declares a state: a struct whose every field is a cell ([`Tracked`]),
/// with [`phase::State`](crate::phase::State) implemented, so phase code
/// can read it through `Rd::state` (F-S0-2).
///
/// ```
/// use kui_core::cells::{Latest, Local};
/// use kui_core::phase::Untracked;
///
/// kui_core::state! {
///     /// A sensor and what its view keeps.
///     pub struct Sensor {
///         pub last: Latest<f64>,
///         pub pinned: Local<bool>,
///         pub probes: [Local<u32>; 2],
///         /// The feed's handle: no phase reads it.
///         pub feed: Untracked<String>,
///     }
/// }
/// ```
///
/// A plain field, which a phase would read untracked, does not compile:
///
/// ```compile_fail,E0277
/// kui_core::state! {
///     struct Sensor { last: f64 }
/// }
/// ```
///
/// A generic state is refused, since its fields' types are not known:
///
/// ```compile_fail
/// use kui_core::cells::Local;
/// kui_core::state! {
///     struct Pair<T> { a: Local<T> }
/// }
/// ```
///
/// Each field gets a [`Lens`](crate::phase::Lens): an associated `const fn`
/// named as the field, taking the state's handle. It reads and writes its
/// field; two calls give equal lenses, from any crate and in any build, so a
/// view's props that hold one still compare, and the lenses of two fields
/// differ. The field's name is taken on the state: a method of that name
/// must be renamed, and a trait function of that name is called through its
/// trait (`Default::default()`). A field's attributes are repeated on its
/// lens, so its docs and its `cfg` carry over; an attribute only a field
/// takes (a derive's helper) does not compile there.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Config, Phases};
///
/// kui_core::state! {
///     pub struct Range { pub low: Local<f64>, pub high: Local<f64> }
/// }
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let st = lease.insert_state(|cx| Range { low: cx.local(1.5), high: cx.local(1.75) });
/// let low = Range::low(st);
/// assert_eq!(low.state(), st);
/// let range = lease.state(st).expect("inserted");
/// assert_eq!(*low.get(range).get(&lease), 1.5);
/// lease.update(st, |range, marks| low.get_mut(range).set(marks, 1.25));
/// assert_eq!(*lease.state(st).expect("inserted").low.get(&lease), 1.25);
/// assert_eq!(*lease.state(st).expect("inserted").high.get(&lease), 1.75);
/// assert_eq!(low, Range::low(st), "two calls are equal");
/// assert_ne!(low, Range::high(st), "two fields differ");
/// let other = lease.insert_state(|cx| Range { low: cx.local(0.0), high: cx.local(0.0) });
/// assert_ne!(low, Range::low(other), "two states differ");
/// ```
///
/// A lens is as visible as its field: from outside the state's module a
/// public field's lens is named, and a private field's is not.
///
/// ```
/// mod book {
///     kui_core::state! {
///         pub struct Book {
///             pub rows: kui_core::cells::Local<u32>,
///             note: kui_core::cells::Local<u32>,
///         }
///     }
/// }
/// fn rows(st: kui_core::phase::StateId<book::Book>) {
///     let _ = book::Book::rows(st);
/// }
/// ```
///
/// ```compile_fail,E0624
/// mod book {
///     kui_core::state! {
///         pub struct Book {
///             pub rows: kui_core::cells::Local<u32>,
///             note: kui_core::cells::Local<u32>,
///         }
///     }
/// }
/// fn note(st: kui_core::phase::StateId<book::Book>) {
///     let _ = book::Book::note(st);
/// }
/// ```
///
/// A fixed array or boxed slice of cells marked `#[cells(name)]` also gets a
/// [`LensAt`](crate::phase::LensAt) of one element, an associated `const fn`
/// called `name` that takes the handle and the index, so a view binds toggle
/// *i* or row *k* with no hand-written `fn`. Write the mark after the
/// field's docs and before its other attributes. It is spelled with the
/// name because a declarative macro cannot form `index_at` from `index`;
/// `<field>_at` is the convention. The lens's `fn` follows the field lens's
/// rule, so two calls compare equal from any module. The mark makes the
/// read lens only, unless it also names a lens to write:
/// `#[cells(index_at, mut index_at_mut)]` adds a
/// [`LensAtMut`](crate::phase::LensAtMut) of one element, `index_at_mut`,
/// for a control that writes its element (a bound checkbox in row *i*, a
/// text field nested in a row). Its read half is `index_at`'s lens, so the
/// two compare equal, and both reach the same element. A field read only
/// is never handed a lens that writes. The second name takes `mut`:
/// `#[cells(index_at, index_at_mut)]` is no mark, and the field fails to
/// compile.
///
/// The macro reads one field per step of its recursion, so a state of more
/// than about 120 fields passes the compiler's default recursion limit;
/// such a crate raises it (`#![recursion_limit = "256"]`).
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Config, Phases};
///
/// kui_core::state! {
///     pub struct Toggles {
///         /// Each toggle's chosen index.
///         #[cells(index_at)]
///         pub index: Box<[Local<u8>]>,
///     }
/// }
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let st = lease.insert_state(|cx| Toggles {
///     index: (0..3).map(|i| cx.local(i)).collect(),
/// });
/// let second = Toggles::index_at(st, 1);
/// assert_eq!(second, Toggles::index_at(st, 1));
/// assert_ne!(second, Toggles::index_at(st, 2));
/// assert_eq!(*second.get(lease.state(st).expect("inserted")).get(&lease), 1);
/// ```
///
/// With a lens to write:
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Config, Phases};
///
/// kui_core::state! {
///     pub struct Lamps {
///         /// Whether each lamp is on.
///         #[cells(on_at, mut on_at_mut)]
///         pub on: [Local<bool>; 2],
///     }
/// }
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let st = lease.insert_state(|cx| Lamps {
///     on: [cx.local(false), cx.local(false)],
/// });
/// let second = Lamps::on_at_mut(st, 1);
/// assert_eq!(second.read(), Lamps::on_at(st, 1));
/// lease.update(st, |lamps, marks| second.get_mut(lamps).set(marks, true));
/// let lamps = lease.state(st).expect("inserted");
/// assert!(*lamps.on[1].get(&lease) && !*lamps.on[0].get(&lease));
/// ```
///
/// A second name without `mut` is no mark:
///
/// ```compile_fail
/// kui_core::state! {
///     struct Lamps { #[cells(on_at, on_at_mut)] on: [kui_core::cells::Local<bool>; 2] }
/// }
/// ```
///
/// A field marked without one has none:
///
/// ```compile_fail,E0599
/// kui_core::state! {
///     struct Lamps { #[cells(on_at)] on: [kui_core::cells::Local<bool>; 2] }
/// }
/// fn write(st: kui_core::phase::StateId<Lamps>) {
///     let _ = Lamps::on_at_mut(st, 1);
/// }
/// ```
///
/// A field that is not an array or boxed slice does not take the mark:
///
/// ```compile_fail,E0277
/// kui_core::state! {
///     struct Book { #[cells(rows_at)] rows: kui_core::cells::Local<u32> }
/// }
/// ```
#[macro_export]
macro_rules! state {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident < $($rest:tt)*
    ) => {
        ::core::compile_error!(::core::concat!(
            "state! makes no generic state (`",
            ::core::stringify!($name),
            "<..>`): a field of a type parameter could be a plain value that a phase reads \
             untracked; name the cells' types",
        ));
    };
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $($fields:tt)*
        }
    ) => {
        $crate::__state_fields! {
            [$(#[$meta])* $vis struct $name]
            []
            $($fields)*
        }
    };
}

/// [`state!`]'s fields, one at a time, so a field marked `#[cells(..)]` is
/// told from the rest: a mark among a field's attributes cannot be matched
/// beside them in one pattern. Not API.
#[doc(hidden)]
#[macro_export]
macro_rules! __state_fields {
    // Every field taken: write the state.
    (
        [$(#[$meta:meta])* $vis:vis struct $name:ident]
        [$({
            [$(#[$field_meta:meta])*]
            $field_vis:vis $field:ident : $ty:ty
            [$($at:tt)*]
        })*]
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $(
                $(#[$field_meta])*
                $field_vis $field: $ty,
            )*
        }

        impl $crate::phase::__state::Sealed for $name {}
        impl $crate::phase::Tracked for $name {}
        impl $crate::phase::State for $name {
            const STATE_TOKEN: $crate::phase::__state::StateToken =
                $crate::phase::__state::StateToken::NEW;
        }

        // Every field is a cell.
        const _: () = {
            const fn tracked<T: $crate::phase::Tracked>() {}
            $(tracked::<$ty>();)*
        };

        // One lens per field, as visible as the field. Its two `fn`s are
        // items, not closures, and never inlined: an optimised build would
        // otherwise copy a `fn` this small into each codegen unit and crate
        // that takes its address, and two calls would compare unequal. They
        // run only through the lens's pointers, so nothing inlined loses.
        #[allow(dead_code, reason = "a state need not name every field's lens")]
        #[allow(
            clippy::self_named_constructors,
            reason = "a field may share its state's name, and its lens the field's"
        )]
        impl $name {
            $(
                #[doc = ::core::concat!(
                    "The lens of `", ::core::stringify!($field),
                    "`: this state's handle and the two ways into the field.",
                )]
                #[doc = ""]
                $(#[$field_meta])*
                #[must_use]
                $field_vis const fn $field(
                    id: $crate::phase::StateId<Self>,
                ) -> $crate::phase::Lens<Self, $ty> {
                    #[inline(never)]
                    fn get(state: &$name) -> &$ty {
                        &state.$field
                    }
                    #[inline(never)]
                    fn get_mut(state: &mut $name) -> &mut $ty {
                        &mut state.$field
                    }
                    $crate::phase::Lens::new(id, get, get_mut)
                }

                $crate::__state_at! {
                    $name [$(#[$field_meta])*] $field_vis $field : $ty [$($at)*]
                }
            )*
        }
    };
    // A field marked `#[cells(name)]` or `#[cells(name, mut name_mut)]`,
    // after its docs.
    (
        [$($head:tt)*]
        [$($done:tt)*]
        $(#[doc = $doc:expr])*
        #[cells($at:ident $(, mut $at_mut:ident)?)]
        $(#[$field_meta:meta])*
        $field_vis:vis $field:ident : $ty:ty
        $(, $($rest:tt)*)?
    ) => {
        $crate::__state_fields! {
            [$($head)*]
            [$($done)* {
                [$(#[doc = $doc])* $(#[$field_meta])*]
                $field_vis $field : $ty
                [$at $(mut $at_mut)?]
            }]
            $($($rest)*)?
        }
    };
    // Any other field.
    (
        [$($head:tt)*]
        [$($done:tt)*]
        $(#[$field_meta:meta])*
        $field_vis:vis $field:ident : $ty:ty
        $(, $($rest:tt)*)?
    ) => {
        $crate::__state_fields! {
            [$($head)*]
            [$($done)* {
                [$(#[$field_meta])*]
                $field_vis $field : $ty
                []
            }]
            $($($rest)*)?
        }
    };
}

/// [`state!`]'s element lens for a field marked `#[cells(name)]`, the lens
/// to write too for `#[cells(name, mut name_mut)]`, and nothing for any
/// other. Its `fn`s are items never inlined, as a field lens's are. Not
/// API.
#[doc(hidden)]
#[macro_export]
macro_rules! __state_at {
    ($name:ident [$($attrs:tt)*] $field_vis:vis $field:ident : $ty:ty []) => {};
    (
        $name:ident [$(#[$field_meta:meta])*] $field_vis:vis $field:ident : $ty:ty [$at:ident]
    ) => {
        #[doc = ::core::concat!(
            "The lens of element `at` of `", ::core::stringify!($field),
            "`: this state's handle, the way into an element, and `at`.",
        )]
        #[doc = ""]
        $(#[$field_meta])*
        #[must_use]
        $field_vis const fn $at(
            id: $crate::phase::StateId<Self>,
            at: u32,
        ) -> $crate::phase::LensAt<Self, <$ty as $crate::phase::__state::Cells>::Cell> {
            #[inline(never)]
            fn get(state: &$name, at: u32) -> &<$ty as $crate::phase::__state::Cells>::Cell {
                $crate::phase::__state::Cells::cell(&state.$field, at)
            }
            $crate::phase::LensAt::new(id, get, at)
        }
    };
    (
        $name:ident [$(#[$field_meta:meta])*] $field_vis:vis $field:ident : $ty:ty
        [$at:ident mut $at_mut:ident]
    ) => {
        $crate::__state_at! {
            $name [$(#[$field_meta])*] $field_vis $field : $ty [$at]
        }

        #[doc = ::core::concat!(
            "The lens of element `at` of `", ::core::stringify!($field),
            "` to write: [`Self::", ::core::stringify!($at),
            "`]'s lens, and the way to write the element: its read half equals `Self::",
            ::core::stringify!($at), "(id, at)`.",
        )]
        #[doc = ""]
        $(#[$field_meta])*
        #[must_use]
        $field_vis const fn $at_mut(
            id: $crate::phase::StateId<Self>,
            at: u32,
        ) -> $crate::phase::LensAtMut<Self, <$ty as $crate::phase::__state::Cells>::Cell> {
            #[inline(never)]
            fn get_mut(
                state: &mut $name,
                at: u32,
            ) -> &mut <$ty as $crate::phase::__state::Cells>::Cell {
                $crate::phase::__state::Cells::cell_mut(&mut state.$field, at)
            }
            // The read half is the read lens itself: one `get` for both.
            Self::$at(id, at).with_mut(get_mut)
        }
    };
}

/// A field of a state, as data: the state's handle and the two ways into
/// the field.
///
/// [`crate::state!`] makes one per field, named as the field
/// (`Range::low(st)`), so a view holds a field in its props the way it
/// holds an [`super::Action`]: `Copy`, and equal when the handle and both
/// `fn`s' addresses are.
///
/// A phase reads the field through [`super::Rd::field`]; a lease or an
/// update projects it with [`Self::get`] and [`Self::get_mut`].
pub struct Lens<S, T> {
    state: StateId<S>,
    get: fn(&S) -> &T,
    get_mut: fn(&mut S) -> &mut T,
}

impl<S: State, T> Lens<S, T> {
    /// The field of `state` that `get` and `get_mut` reach.
    ///
    /// `get` and `get_mut` must reach the same field: a widget reads its
    /// field through one and writes it through the other, so a pair that
    /// disagrees shows one field and edits another. Nothing checks it here
    /// (both are plain `fn`s; [`crate::state!`]'s are right by
    /// construction); a text field's debug build checks it when it mounts.
    pub const fn new(state: StateId<S>, get: fn(&S) -> &T, get_mut: fn(&mut S) -> &mut T) -> Self {
        Self {
            state,
            get,
            get_mut,
        }
    }

    /// The state it names a field of.
    #[must_use]
    pub const fn state(self) -> StateId<S> {
        self.state
    }

    /// Its field of `state`: no edge, as [`super::Rd::state`] records none.
    pub fn get(self, state: &S) -> &T {
        (self.get)(state)
    }

    /// Its field of `state`, to write.
    pub fn get_mut(self, state: &mut S) -> &mut T {
        (self.get_mut)(state)
    }
}

impl<S, T> Clone for Lens<S, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, T> Copy for Lens<S, T> {}

impl<S, T> PartialEq for Lens<S, T> {
    /// The same handle and the same two `fn`s, by address. Two `fn`s the
    /// linker merged have identical bodies, so they are equal; the same
    /// `fn` at two addresses only costs a rebind.
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state
            && std::ptr::fn_addr_eq(self.get, other.get)
            && std::ptr::fn_addr_eq(self.get_mut, other.get_mut)
    }
}

impl<S, T> Eq for Lens<S, T> {}

impl<S, T> fmt::Debug for Lens<S, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lens")
            .field("state", &self.state)
            .field("get", &(self.get as *const ()))
            .field("get_mut", &(self.get_mut as *const ()))
            .finish()
    }
}

impl<W: State> Lens<W, W> {
    /// The identity lens: the whole state. A writer on a top-level state
    /// takes it where a nested one takes its field's lens.
    ///
    /// Two calls in one crate compare equal. Its `fn`s are generic, so a
    /// release build makes them once per crate that calls this, and two
    /// lenses made in two crates may compare unequal: a view that rebinds on
    /// that pays one rebind, never a wrong read.
    #[must_use]
    pub const fn whole(state: StateId<W>) -> Self {
        Self::new(state, whole::<W>, whole_mut::<W>)
    }
}

#[inline(never)]
const fn whole<S>(state: &S) -> &S {
    state
}

#[inline(never)]
const fn whole_mut<S>(state: &mut S) -> &mut S {
    state
}

/// An element of a state's array field, as data: the state's handle, the
/// way into element `at`, and `at`.
///
/// Where a [`Lens`] names one field, a `LensAt` names toggle *i* or row *k*,
/// so any `of(..)` that takes a lens can bind one element. It is `Copy`, at
/// most 24 bytes in a release build, and equal when the handle, the `fn`'s
/// address and `at` are, so a view's props that hold one rebind only when
/// it names another element.
///
/// [`crate::state!`] makes one for a field marked `#[cells(name)]`. A
/// hand-written `get` (a key mapped to a row, say) must be an item marked
/// `#[inline(never)]`, never a closure: an optimised build copies a `fn`
/// this small into each codegen unit and crate that takes its address, and
/// two equal lenses would then compare unequal and rebind every Build. What
/// an `at` past the field's length does is `get`'s choice (the macro's
/// panics, as indexing does); KUI's widgets never build one.
///
/// A phase reads the element through [`super::Rd::field_at`], which records
/// no edge of its own: the reads of the element's cells do.
pub struct LensAt<S, C> {
    state: StateId<S>,
    get: fn(&S, u32) -> &C,
    at: u32,
}

impl<S: State, C> LensAt<S, C> {
    /// Element `at` of `state`, reached by `get`.
    pub const fn new(state: StateId<S>, get: fn(&S, u32) -> &C, at: u32) -> Self {
        Self { state, get, at }
    }

    /// The state it names an element of.
    #[must_use]
    pub const fn state(self) -> StateId<S> {
        self.state
    }

    /// The element's index.
    #[must_use]
    pub const fn at(self) -> u32 {
        self.at
    }

    /// The same field's element `at`.
    #[must_use]
    pub const fn with_at(self, at: u32) -> Self {
        Self { at, ..self }
    }

    /// Its element of `state`: no edge, as [`super::Rd::state`] records
    /// none.
    pub fn get(self, state: &S) -> &C {
        (self.get)(state, self.at)
    }

    /// This lens, writing through `get_mut`: a [`LensAtMut`] whose read
    /// half is `self`. `get_mut` follows [`LensAtMut::new`]'s rules: an item
    /// marked `#[inline(never)]` that reaches the element `get` does.
    #[must_use]
    pub const fn with_mut(self, get_mut: fn(&mut S, u32) -> &mut C) -> LensAtMut<S, C> {
        LensAtMut {
            read: self,
            get_mut,
        }
    }
}

impl<S, C> Clone for LensAt<S, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, C> Copy for LensAt<S, C> {}

impl<S, C> PartialEq for LensAt<S, C> {
    /// The same handle, the same `fn` by address, and the same `at`.
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state
            && std::ptr::fn_addr_eq(self.get, other.get)
            && self.at == other.at
    }
}

impl<S, C> Eq for LensAt<S, C> {}

impl<S, C> fmt::Debug for LensAt<S, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LensAt")
            .field("state", &self.state)
            .field("get", &(self.get as *const ()))
            .field("at", &self.at)
            .finish()
    }
}

/// A [`LensAt`] that also writes: for a source a widget writes through (a
/// text field nested in a row), never for one it only reads.
///
/// `get_mut` follows `get`'s rule: an item marked `#[inline(never)]`. Two
/// are equal when their reads and their `get_mut`s are.
pub struct LensAtMut<S, C> {
    read: LensAt<S, C>,
    get_mut: fn(&mut S, u32) -> &mut C,
}

impl<S: State, C> LensAtMut<S, C> {
    /// Element `at` of `state`, read through `get` and written through
    /// `get_mut`.
    ///
    /// `get` and `get_mut` must reach the same element for every `at`: a
    /// widget reads its element through one and writes it through the other,
    /// so a pair that disagrees shows one element and edits another. Nothing
    /// checks it here (both are plain `fn`s); a text field's debug build
    /// checks it when it mounts.
    pub const fn new(
        state: StateId<S>,
        get: fn(&S, u32) -> &C,
        get_mut: fn(&mut S, u32) -> &mut C,
        at: u32,
    ) -> Self {
        Self {
            read: LensAt::new(state, get, at),
            get_mut,
        }
    }

    /// The read half.
    #[must_use]
    pub const fn read(self) -> LensAt<S, C> {
        self.read
    }

    /// The state it names an element of.
    #[must_use]
    pub const fn state(self) -> StateId<S> {
        self.read.state
    }

    /// The element's index.
    #[must_use]
    pub const fn at(self) -> u32 {
        self.read.at
    }

    /// The same field's element `at`.
    #[must_use]
    pub const fn with_at(self, at: u32) -> Self {
        Self {
            read: self.read.with_at(at),
            ..self
        }
    }

    /// Its element of `state`.
    pub fn get(self, state: &S) -> &C {
        self.read.get(state)
    }

    /// Its element of `state`, to write.
    pub fn get_mut(self, state: &mut S) -> &mut C {
        (self.get_mut)(state, self.read.at)
    }
}

impl<S, C> Clone for LensAtMut<S, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, C> Copy for LensAtMut<S, C> {}

impl<S, C> PartialEq for LensAtMut<S, C> {
    /// Equal reads and the same `get_mut`, by address.
    fn eq(&self, other: &Self) -> bool {
        self.read == other.read && std::ptr::fn_addr_eq(self.get_mut, other.get_mut)
    }
}

impl<S, C> Eq for LensAtMut<S, C> {}

impl<S, C> fmt::Debug for LensAtMut<S, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LensAtMut")
            .field("read", &self.read)
            .field("get_mut", &(self.get_mut as *const ()))
            .finish()
    }
}

/// Plain data in a state that no phase reads: a cache, a handle, a setting.
///
/// It opens only with a [`Lease`] ([`Self::get`]) or through `&mut`
/// ([`Self::get_mut`]: an update, an ingest, an [`super::ActionCx`]).
/// Phase code holds `&S` and no lease, so it cannot read it:
///
/// ```compile_fail,E0596
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Body, PaintCx, Rd, StateId, Untracked, lane::Paint};
/// kui_core::state! { struct Book { rows: Local<u32>, note: Untracked<String> } }
/// struct View { st: StateId<Book>, len: usize }
/// impl Body for View {
///     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.len = rd.state(self.st).note.get_mut().len();
///     }
/// }
/// ```
///
/// Nor through its field, a deref or a clone, each of which would be a
/// read the phase does not record:
///
/// ```compile_fail,E0616
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Body, PaintCx, Rd, StateId, Untracked, lane::Paint};
/// # kui_core::state! { struct Book { rows: Local<u32>, note: Untracked<String> } }
/// # struct View { st: StateId<Book>, len: usize }
/// # impl Body for View {
/// #     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.len = rd.state(self.st).note.0.len();
/// #     }
/// # }
/// ```
///
/// ```compile_fail,E0614
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Body, PaintCx, Rd, StateId, Untracked, lane::Paint};
/// # kui_core::state! { struct Book { rows: Local<u32>, note: Untracked<String> } }
/// # struct View { st: StateId<Book>, len: usize }
/// # impl Body for View {
/// #     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.len = (*rd.state(self.st).note).len();
/// #     }
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Body, PaintCx, Rd, StateId, Untracked, lane::Paint};
/// # kui_core::state! { struct Book { rows: Local<u32>, note: Untracked<String> } }
/// # struct View { st: StateId<Book>, len: usize }
/// # impl Body for View {
/// #     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.len = rd.state(self.st).note.clone().into_inner().len();
/// #     }
/// # }
/// ```
///
/// The twin reads it with a lease, outside the phases:
///
/// ```
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Config, Phases, Untracked};
/// kui_core::state! { struct Book { rows: Local<u32>, note: Untracked<String> } }
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let st = lease.insert_state(|cx| Book {
///     rows: cx.local(0),
///     note: Untracked::new("kept".to_owned()),
/// });
/// let book = lease.state(st).expect("inserted");
/// assert_eq!(book.note.get(&lease), "kept");
/// ```
#[derive(Default)]
pub struct Untracked<T>(T);

impl<T> Untracked<T> {
    /// `value`, which no phase reads.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// The value, read outside the phases.
    pub const fn get(&self, _lease: &Lease<'_>) -> &T {
        &self.0
    }

    /// The value, through `&mut` of its state.
    pub const fn get_mut(&mut self) -> &mut T {
        &mut self.0
    }

    /// The value.
    pub fn into_inner(self) -> T {
        self.0
    }

    /// Shared reference for terminal `Props` side-effect lookups (`PropsCx::untracked`).
    pub(super) const fn get_ref(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Untracked<T> {
    /// Nothing of the value: printing it would read it untracked.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Untracked(..)")
    }
}

/// Plain data a [`Frozen`] field may hold: the integer types, `bool`, and
/// fixed arrays of them. No reference, pointer or cell, so nothing in it
/// can change behind its state's back.
///
/// Sealed: only kui-core implements it.
pub trait Plain: plain_seal::Seal + Copy + Send + Sync + 'static {}

/// The seal on [`Plain`], in a private module: no other crate can name
/// it, so none can implement [`Plain`] (`state!` never needs to).
mod plain_seal {
    pub trait Seal {}
}

macro_rules! plain {
    ($($ty:ty),*) => {$(
        impl plain_seal::Seal for $ty {}
        impl Plain for $ty {}
    )*};
}

plain!(
    u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, bool
);

impl<T: Plain, const N: usize> plain_seal::Seal for [T; N] {}
impl<T: Plain, const N: usize> Plain for [T; N] {}

/// A state's field set when the state is made ([`StateCx::frozen`]) and
/// never written: a phase reads it through its state with no edge, since
/// nothing can change it.
///
/// It has no setter, no `get_mut` and no `Default`, and holds only
/// [`Plain`] data. A value that changes is a cell. The type does not stop
/// the state's own module from replacing the whole field through `&mut`
/// (an update, or a field lens): never do that, since its readers keep no
/// edge and would not run again.
///
/// ```
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Config, Frozen, Phases};
/// kui_core::state! { struct Bases { base: Frozen<[u16; 4]>, rows: Local<u32> } }
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let st = lease.insert_state(|cx| Bases {
///     base: cx.frozen([1, 2, 3, 4]),
///     rows: cx.local(0),
/// });
/// assert_eq!(lease.state(st).expect("inserted").base.get()[2], 3);
/// ```
///
/// Only a state's constructor makes one:
///
/// ```compile_fail,E0423
/// # use kui_core::phase::Frozen;
/// let _ = Frozen([1_u16; 4]);
/// ```
pub struct Frozen<T: Plain>(T);

impl<T: Plain> Frozen<T> {
    /// The value, in any phase, recording no edge: it never changes.
    #[inline]
    #[must_use]
    pub const fn get(&self) -> &T {
        &self.0
    }
}

impl<T: Plain + fmt::Debug> fmt::Debug for Frozen<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Frozen").field(&self.0).finish()
    }
}

/// A state of type `S` in a window ([`super::Lease::insert_state`]). It is
/// `Copy` and names its state only as a type; a removed state's id reads
/// nothing.
pub struct StateId<S> {
    handle: Handle<StateBox>,
    state: PhantomData<fn() -> S>,
}

impl<S> Clone for StateId<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for StateId<S> {}

impl<S> PartialEq for StateId<S> {
    fn eq(&self, other: &Self) -> bool {
        self.handle == other.handle
    }
}

impl<S> Eq for StateId<S> {}

impl<S> StateId<S> {
    /// The same state with its type forgotten, for a store that keeps
    /// states of many types, or one state's type it cannot name.
    #[must_use]
    pub const fn erased(self) -> ErasedStateId {
        ErasedStateId(self.handle)
    }

    /// The state's slot, whatever its type.
    pub(crate) const fn key(self) -> StateKey {
        self.handle
    }

    /// The id of the state in slot `key`, named as an `S` (a memo's own
    /// state).
    pub(crate) const fn from_key(key: StateKey) -> Self {
        Self {
            handle: key,
            state: PhantomData,
        }
    }
}

impl<S> fmt::Debug for StateId<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StateId({:?})", self.handle)
    }
}

/// A state's slot, whatever its type ([`StateId::key`]).
pub(crate) type StateKey = Handle<StateBox>;

/// A state's id with its type forgotten, made by [`StateId::erased`].
///
/// It is `Copy`, and equal only to the id of the same state of the same
/// window: keep it with the window that made it. A state put in a removed
/// one's place gets another id, so an id kept past its state's removal
/// never names its successor. Its order is stable but otherwise
/// unspecified.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ErasedStateId(StateKey);

impl ErasedStateId {
    /// The state's slot.
    pub(crate) const fn key(self) -> StateKey {
        self.0
    }
}

impl<S> From<StateId<S>> for ErasedStateId {
    fn from(id: StateId<S>) -> Self {
        Self(id.handle)
    }
}

impl fmt::Debug for ErasedStateId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ErasedStateId({:?})", self.0)
    }
}

/// The most states one node makes at its init
/// ([`super::InitCx::state`]).
pub const MAX_OWNED: usize = 4;

/// The states a node made at its init ([`super::Body::init`]), which the
/// core frees at its unmount ([`super::owners::Owners`]).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Owned([Option<ErasedStateId>; MAX_OWNED]);

impl Owned {
    /// No state.
    pub(crate) const NONE: Self = Self([None; MAX_OWNED]);

    /// Keep `id`; false, keeping nothing, when [`MAX_OWNED`] are kept.
    pub(crate) fn push(&mut self, id: impl Into<ErasedStateId>) -> bool {
        let Some(slot) = self.0.iter_mut().find(|slot| slot.is_none()) else {
            return false;
        };
        *slot = Some(id.into());
        true
    }

    /// The states kept, in the order they were made.
    pub(crate) fn iter(&self) -> impl Iterator<Item = ErasedStateId> + '_ {
        self.0.iter().map_while(|slot| *slot)
    }

    /// How many are kept.
    pub(crate) fn len(&self) -> usize {
        self.iter().count()
    }

    /// Whether none is.
    pub(crate) const fn is_empty(&self) -> bool {
        self.0[0].is_none()
    }

    /// The first state of type `S` kept, as `states` holds it: `None`
    /// when none is (or it was removed).
    pub(crate) fn find<S: Send + 'static>(&self, states: &States) -> Option<StateId<S>> {
        self.iter()
            .map(|id| StateId::from_key(id.key()))
            .find(|&id| states.get::<S>(id).is_some())
    }
}

impl fmt::Debug for Owned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// A state's value, the source ids of the locals and memos made with it,
/// and its memos.
pub(crate) struct StateBox {
    /// The state `S`, in a `[S; 1]` ([`super::pool`]).
    value: Box<dyn Any + Send>,
    lists: Lists,
    /// It owns an inbox, a latest map or a row table (`Lease::own_inbox`):
    /// its removal scans the window's inboxes, which a state that owns none
    /// skips.
    inboxes: bool,
}

/// What a state's locals and memos take beside its value; the lists stay
/// with its box for the next state of the type, which fills as much.
#[derive(Default)]
struct Lists {
    /// Its locals' and memos' source ids.
    locals: Vec<u32>,
    memos: Vec<MemoKey>,
}

impl Beside for Lists {
    fn heap(&self) -> usize {
        self.locals.capacity() * size_of::<u32>() + self.memos.capacity() * size_of::<MemoKey>()
    }
}

/// The local source ids: the UI thread's, past the cells' range. No lock,
/// no atomic.
#[derive(Debug)]
struct Sources {
    /// The first id a state can take: the window's locale facts take the
    /// three before it and never free them.
    first: u32,
    next: u32,
    free: Vec<u32>,
}

impl Sources {
    fn take(&mut self) -> u32 {
        self.free.pop().unwrap_or_else(|| {
            let src = self.next;
            self.next = src.checked_add(1).expect("fewer than 2^32 sources");
            src
        })
    }

    /// Room for every id given so far to be free at once, so that no
    /// removal grows the list.
    fn fit_free(&mut self) {
        let given = (self.next - self.first) as usize;
        self.free.reserve(given.saturating_sub(self.free.len()));
    }
}

/// Where a new state of type `S` gets its locals' and memos' ids
/// ([`super::Lease::insert_state`]).
pub struct StateCx<'a, S> {
    sources: &'a mut Sources,
    memos: &'a mut Memos,
    lists: Lists,
    state: PhantomData<fn() -> S>,
}

impl<S: Send + 'static> StateCx<'_, S> {
    /// A local holding `value`, with its own source id, freed with the
    /// state.
    ///
    /// # Panics
    ///
    /// When the window has made 2^32 sources at once.
    pub fn local<T>(&mut self, value: T) -> Local<T> {
        let src = self.sources.take();
        self.lists.locals.push(src);
        Local::tracked(value, src)
    }

    /// A field holding `value` for the state's life ([`Frozen`]): read with
    /// no edge, never written. It takes no source id.
    #[allow(
        clippy::unused_self,
        reason = "only a state's constructor holds a `StateCx`, so only it makes one"
    )]
    pub const fn frozen<T: Plain>(&self, value: T) -> Frozen<T> {
        Frozen(value)
    }

    /// A memo of `f` over the state: computed when first read, and again
    /// when read after an input changed; a result equal to the last one
    /// keeps it, so its readers do not run. It has its own source id and is
    /// freed with the state. `f` reads through its `Rd` as a phase does,
    /// and those reads are its inputs.
    ///
    /// # Panics
    ///
    /// When the window has made 2^32 sources at once.
    pub fn memo<T: PartialEq + Send + 'static>(
        &mut self,
        f: fn(&Rd<'_, lane::Memo>, StateId<S>) -> T,
    ) -> Memo<T> {
        let src = self.sources.take();
        self.lists.locals.push(src);
        let memo = self.memos.insert(src, f);
        self.lists.memos.push(memo.key());
        memo
    }
}

/// What a removed state frees ([`States::remove_key`]), in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Freed {
    /// One of its memos.
    Memo(MemoKey),
    /// One of its locals' or memos' source ids.
    Source(u32),
}

/// A window's states, by [`StateId`], and its locale facts.
pub(crate) struct States {
    slab: Slab<StateBox>,
    sources: Sources,
    /// The window's locale facts ([`super::locale`]): boxed, outside the
    /// slab, so no state count or id moves; their locals hold the first
    /// source ids.
    facts: Box<Facts>,
    /// The boxes and lists of the states removed, for the next ones.
    spare: Box<Pool<Lists>>,
}

impl States {
    /// No state; local ids start at `first`, past the cells' ids, and the
    /// locale facts' three locals take the first three.
    pub(crate) fn new(first: u32) -> Self {
        let mut sources = Sources {
            first,
            next: first,
            free: Vec::new(),
        };
        let facts = Box::new(Facts::new([sources.take(), sources.take(), sources.take()]));
        // Never freed: no removal needs room for them.
        sources.first = sources.next;
        Self {
            slab: Slab::new(),
            sources,
            facts,
            spare: Box::default(),
        }
    }

    /// The window's locale facts.
    pub(crate) fn facts(&self) -> &Facts {
        &self.facts
    }

    /// The window's locale facts, to set.
    pub(crate) fn facts_mut(&mut self) -> &mut Facts {
        &mut self.facts
    }

    /// A new state, made by `make`; its memos join `memos`, bound to it.
    pub(crate) fn insert<S: Send + 'static>(
        &mut self,
        memos: &mut Memos,
        make: impl FnOnce(&mut StateCx<'_, S>) -> S,
    ) -> StateId<S> {
        let (room, lists) = self.spare.take().unzip();
        let mut cx = StateCx {
            sources: &mut self.sources,
            memos,
            lists: lists.unwrap_or_default(),
            state: PhantomData,
        };
        let value = make(&mut cx);
        let StateCx {
            sources,
            memos,
            lists,
            ..
        } = cx;
        sources.fit_free();
        let handle = self.slab.insert(StateBox {
            value: pool::boxed(room, value),
            lists,
            inboxes: false,
        });
        if let Some(state) = self.slab.get(handle) {
            for &key in &state.lists.memos {
                memos.bind(key, handle);
            }
        }
        StateId {
            handle,
            state: PhantomData,
        }
    }

    /// Remove the state in slot `key`, whatever its type, and drop it,
    /// handing `gone` each of its memos, then each of its locals' and
    /// memos' ids, which are free to reuse. Returns whether it existed.
    pub(crate) fn remove_key(&mut self, key: StateKey, mut gone: impl FnMut(Freed)) -> bool {
        let Some(state) = self.slab.remove(key) else {
            return false;
        };
        let StateBox {
            value, mut lists, ..
        } = state;
        for memo in lists.memos.drain(..) {
            gone(Freed::Memo(memo));
        }
        for &src in &lists.locals {
            gone(Freed::Source(src));
        }
        self.sources.free.append(&mut lists.locals);
        self.spare.put(value, lists);
        true
    }

    /// Note that the state in slot `key` owns an inbox, a latest map or a
    /// row table.
    pub(crate) fn note_inbox(&mut self, key: StateKey) {
        if let Some(state) = self.slab.get_mut(key) {
            state.inboxes = true;
        }
    }

    /// Whether the state in slot `key` was given an inbox, a latest map or
    /// a row table ([`Self::note_inbox`]).
    pub(crate) fn owns_inbox(&self, key: StateKey) -> bool {
        self.slab.get(key).is_some_and(|state| state.inboxes)
    }

    pub(crate) fn get<S: Send + 'static>(&self, id: StateId<S>) -> Option<&S> {
        let [state] = self.slab.get(id.handle)?.value.downcast_ref()?;
        Some(state)
    }

    /// One past the largest local or memo source id given so far (the
    /// cells' end while none was given).
    pub(crate) const fn sources_end(&self) -> u32 {
        self.sources.next
    }

    pub(crate) fn get_mut<S: Send + 'static>(&mut self, id: StateId<S>) -> Option<&mut S> {
        let [state] = self.slab.get_mut(id.handle)?.value.downcast_mut()?;
        Some(state)
    }

    /// How many states there are.
    pub(crate) fn len(&self) -> usize {
        self.slab.len()
    }
}

impl fmt::Debug for States {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("States")
            .field("states", &self.slab.len())
            .field("sources", &self.sources)
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use crate::phase::{Config, Phases};

    crate::state! {
        struct Book {
            rows: Local<u32>,
            note: Untracked<String>,
        }
    }

    crate::state! {
        struct Pair {
            a: Local<u32>,
            b: Local<u32>,
        }
    }

    fn get_a(pair: &Pair) -> &Local<u32> {
        &pair.a
    }

    fn mut_a(pair: &mut Pair) -> &mut Local<u32> {
        &mut pair.a
    }

    fn mut_b(pair: &mut Pair) -> &mut Local<u32> {
        &mut pair.b
    }

    /// Two lenses that differ only in the write `fn` differ: equality
    /// compares both `fn`s, not the read alone.
    #[test]
    fn lenses_differ_by_their_write_fn() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let st = phases.lease().insert_state(|cx| Pair {
            a: cx.local(0),
            b: cx.local(0),
        });
        assert_eq!(Lens::new(st, get_a, mut_a), Lens::new(st, get_a, mut_a));
        assert_ne!(Lens::new(st, get_a, mut_a), Lens::new(st, get_a, mut_b));
    }

    /// The lists a state leaves with its box come back empty: the next
    /// state's removal frees its own ids, and no id is given to two.
    #[test]
    fn a_states_lists_come_back_empty() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let mut pair = || {
            lease.insert_state(|cx| Pair {
                a: cx.local(0),
                b: cx.local(0),
            })
        };
        let first = pair();
        let kept = [pair(), pair()];
        assert!(lease.remove_state(first));
        let second = lease.insert_state(|cx| Pair {
            a: cx.local(0),
            b: cx.local(0),
        });
        assert!(lease.remove_state(second));
        let mut made = kept.to_vec();
        for _ in 0..3 {
            made.push(lease.insert_state(|cx| Pair {
                a: cx.local(0),
                b: cx.local(0),
            }));
        }
        let mut srcs = Vec::new();
        for id in made {
            let pair = lease.state(id).expect("inserted");
            srcs.extend([pair.a.src(), pair.b.src()]);
        }
        srcs.sort_unstable();
        srcs.dedup();
        assert_eq!(srcs.len(), 10, "five states of two locals each");
    }

    crate::state! {
        struct Sum {
            n: Local<u32>,
            twice: Memo<u32>,
        }
    }

    /// However many states take a box in turn, its lists name the last
    /// one's ids alone: they never grow.
    #[test]
    fn a_states_lists_name_its_own_ids_alone() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        for _ in 0..5 {
            let id = phases.lease().insert_state(|cx| Sum {
                n: cx.local(1),
                twice: cx.memo(|rd, id: StateId<Sum>| *rd.local(&rd.state(id).n) * 2),
            });
            let lists = &phases.states.slab.get(id.handle).expect("inserted").lists;
            assert_eq!((lists.locals.len(), lists.memos.len()), (2, 1));
            assert!(phases.lease().remove_state(id));
        }
    }

    /// A lens is its handle and its two `fn`s, nothing more, in debug and
    /// release alike.
    #[test]
    fn a_lens_is_a_handle_and_two_fns() {
        type Parts = (StateId<Pair>, fn(&Pair) -> &u32, fn(&mut Pair) -> &mut u32);
        assert_eq!(size_of::<Lens<Pair, u32>>(), size_of::<Parts>());
    }

    /// An untracked field is written through its state and read with a
    /// lease; its `Debug` shows nothing of it.
    #[test]
    fn untracked_fields_are_written_through_their_state() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Book {
            rows: cx.local(0),
            note: Untracked::new("draft".to_owned()),
        });
        lease.update(st, |book, _| book.note.get_mut().push_str(" two"));
        let book = lease.state(st).expect("inserted");
        assert_eq!(book.note.get(&lease), "draft two");
        assert_eq!(*book.rows.get(&lease), 0);
        assert_eq!(format!("{:?}", book.note), "Untracked(..)");
        assert_eq!(Untracked::new(3).into_inner(), 3);
    }
}
