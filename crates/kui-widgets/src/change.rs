//! The value API every form control shares: [`Change`], [`OnChange`],
//! [`Bind`] and [`Put`].
//!
//! A control never keeps its own copy of the value. It reads the app's
//! cell and asks for a change: `::of(source, on_change)` hands the change
//! to the app, and `::bind(lens)` writes it into a [`Local`] the lens
//! names, which is `::of(source, Put(lens))` with the lens itself (or, for
//! an element of an array, its read-only [`LensAt`]) as the source.

use kui_core::cells::Local;
use kui_core::phase::{Action, Lease, Lens, LensAt, LensAtMut, State};

/// A change the user asked for: what the value was, and what they chose.
///
/// A control hands one over each time the user acts on it, in the input's
/// handler, and never for a value the app writes. `from` is the source's
/// value when the input was handled; `to` may equal it: a click on a mixed
/// box that is already on asks for on. Equal `from` and `to` say only that
/// the value cell does not change. Such a click can change what the box
/// shows, through the app's own mixed cell, which a `Change` does not
/// carry: an undo history kept for a mixed box records that cell's step
/// too. A `bool` source whose state is gone reads `false`, and a [`Put`]
/// into that state writes nothing; what runs after it still gets the
/// change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Change<T> {
    /// The source's value when the input was handled.
    pub from: T,
    /// The value the user chose.
    pub to: T,
}

/// What a control does with the value the user chose.
///
/// Implemented for `()` (nothing), `Option<A>` (`A`'s, if any), `(A, B)`
/// (both, in order), [`Put`] (writes a [`Local`]) and an [`Action`] fired
/// with the [`Change`], so its reducer has the old value too (undo needs
/// it). [`Action::on`] and [`Action::with`] fire with the change and
/// ignore it.
pub trait OnChange<T: Copy>: Copy + PartialEq + Send + 'static {
    /// Act on `change` through the window's lease, in the input's handler.
    fn change(&self, lease: &mut Lease<'_>, change: Change<T>);
}

impl<T: Copy> OnChange<T> for () {
    #[inline]
    fn change(&self, _lease: &mut Lease<'_>, _change: Change<T>) {}
}

impl<T: Copy, A: OnChange<T>> OnChange<T> for Option<A> {
    #[inline]
    fn change(&self, lease: &mut Lease<'_>, change: Change<T>) {
        if let Some(on) = self {
            on.change(lease, change);
        }
    }
}

impl<T: Copy, A: OnChange<T>, B: OnChange<T>> OnChange<T> for (A, B) {
    #[inline]
    fn change(&self, lease: &mut Lease<'_>, change: Change<T>) {
        self.0.change(lease, change);
        self.1.change(lease, change);
    }
}

// One form for an action, the one taking the whole change: a second impl
// (an `Action<S, M, T>` taking the value alone) leaves `Action::on`'s
// argument type open, and every `.then(Action::on(..))` stops compiling
// ("type annotations needed"). The checkbox's doctest compiles that call.
impl<S, M, T> OnChange<T> for Action<S, M, Change<T>>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + Send + 'static,
{
    #[inline]
    fn change(&self, lease: &mut Lease<'_>, change: Change<T>) {
        lease.fire(self, change);
    }
}

mod sealed {
    /// Only the lens types bind.
    pub trait Sealed {}
}

/// Where a bound control reads and writes: a [`Lens`] on a [`Local`], or
/// a [`LensAtMut`] on one element of an array of them.
///
/// It exists only for `Local` cells, the ones the window writes: a cell a
/// worker owns (a `Latest`) takes the controlled form, `::of(..)`, and
/// its worker's answer.
pub trait Bind<T>: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// What the control reads: the lens itself, or the element's
    /// read-only [`LensAt`].
    type Read: Copy + PartialEq + Send + 'static;

    /// The lens the control reads through.
    #[doc(hidden)]
    fn source(self) -> Self::Read;

    /// Write `to` into the cell; an equal value marks nothing.
    #[doc(hidden)]
    fn put(self, lease: &mut Lease<'_>, to: T);
}

impl<S, T> sealed::Sealed for Lens<S, Local<T>> {}
impl<S, T> sealed::Sealed for LensAtMut<S, Local<T>> {}

impl<S: State, T: Copy + PartialEq + Send + 'static> Bind<T> for Lens<S, Local<T>> {
    type Read = Self;

    #[inline]
    fn source(self) -> Self {
        self
    }

    #[inline]
    fn put(self, lease: &mut Lease<'_>, to: T) {
        let _ = lease.update(self.state(), |state, marks| {
            #[cfg(debug_assertions)]
            let read = std::ptr::from_ref(self.get(state));
            let cell = self.get_mut(state);
            #[cfg(debug_assertions)]
            one_cell(read, cell);
            cell.set(marks, to)
        });
    }
}

impl<S: State, T: Copy + PartialEq + Send + 'static> Bind<T> for LensAtMut<S, Local<T>> {
    type Read = LensAt<S, Local<T>>;

    #[inline]
    fn source(self) -> LensAt<S, Local<T>> {
        // The element's own read-only lens (`LensAtMut::read`, inherent).
        LensAtMut::read(self)
    }

    #[inline]
    fn put(self, lease: &mut Lease<'_>, to: T) {
        let _ = lease.update(self.state(), |state, marks| {
            #[cfg(debug_assertions)]
            let read = std::ptr::from_ref(self.get(state));
            let cell = self.get_mut(state);
            #[cfg(debug_assertions)]
            one_cell(read, cell);
            cell.set(marks, to)
        });
    }
}

/// A lens's two accessors reach one cell: a bound control that showed one
/// and wrote the other would never show what it wrote (debug builds).
#[cfg(debug_assertions)]
fn one_cell<T>(read: *const Local<T>, write: &mut Local<T>) {
    debug_assert!(
        std::ptr::eq(read, &raw const *write),
        "a bound control's lens reads one cell and writes another"
    );
}

/// Writes the value the user chose into the app's own cell: the
/// [`OnChange`] of a bound control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Put<L>(pub L);

impl<T: Copy, L: Bind<T>> OnChange<T> for Put<L> {
    #[inline]
    fn change(&self, lease: &mut Lease<'_>, change: Change<T>) {
        self.0.put(lease, change.to);
    }
}
