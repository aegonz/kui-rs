//! The value API every form control shares: [`Change`] and [`Commit`],
//! what a control does with them ([`OnChange`], [`OnCommit`], [`Put`],
//! [`To`]), and where it reads its value ([`ValueSource`], [`ReadSource`],
//! [`Bind`]).
//!
//! A control never keeps its own copy of the value. It reads the app's
//! cell and asks for a change: `::of(source, on_change)` hands the change
//! to the app, and `::bind(lens)` writes it into a [`Local`] the lens
//! names, which is `::of(source, Put(lens))` with the lens itself (or, for
//! an element of an array, its read-only [`LensAt`]) as the source.
//!
//! A value that is not `Copy` (a text field's text) is never handed: it
//! lives in the app's own edit state, which holds both ends of a change,
//! and the control only signals.

use kui_core::cells::Local;
use kui_core::numeric::Fixed;
use kui_core::phase::{Action, Lease, Lens, LensAt, LensAtMut, Memo, Rd, State, lane};

use crate::segmented::CopyCell;

/// A change the user asked for: what the value was, and what they chose.
///
/// A control hands one over each time the user acts on it, in the input's
/// handler, and never for a value the app writes. `from` is the source's
/// value when the input was handled; `to` may equal it: a click on a mixed
/// box that is already on asks for on. Equal `from` and `to` say only that
/// the value cell does not change. Such a click can change what the box
/// shows, through the app's own mixed cell, which a `Change` does not
/// carry: an undo history kept for a mixed box records that cell's step
/// too. A control whose source's state is gone asks for nothing, and a
/// [`Put`] into a state that is gone writes nothing.
///
/// A control with an `on_commit` also hands a [`Commit`] when a gesture
/// ends; undo records the commit, not each change.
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
/// ignore it. [`To`] fires an action with the new value alone.
///
/// ```
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Action, ActionCx, Marks, StateId};
/// # use kui_widgets::{Change, Commit, OnChange, To};
/// # kui_core::state! { struct Prefs { sounds: Local<bool>, saves: Local<u32> } }
/// # fn save(prefs: &mut Prefs, marks: &mut Marks) {
/// #     prefs.saves.edit(marks, |n| *n += 1);
/// # }
/// # fn set(cx: &mut ActionCx<'_>, st: StateId<Prefs>, (): (), on: bool) {
/// #     let _ = cx.update(st, |prefs, marks| prefs.sounds.set(marks, on));
/// # }
/// /// A control's change seat, as a checkbox's `.then` is.
/// fn then<C: OnChange<bool>>(on: C) -> C {
///     on
/// }
/// fn flipped(cx: &mut ActionCx<'_>, st: StateId<Prefs>, (): (), c: Change<bool>) {
///     let _ = cx.update(st, |prefs, marks| prefs.sounds.set(marks, c.to));
/// }
/// fn wire(st: StateId<Prefs>) {
///     let _ = then(Action::new(st, (), flipped));
///     let _ = then(Action::on(st, save));
///     let _ = then(To(Action::new(st, (), set)));
/// }
/// ```
///
/// A reducer of a [`Commit`] does not fit: a change is one act, not the
/// end of a gesture.
///
/// ```compile_fail,E0277
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Action, ActionCx, Marks, StateId};
/// # use kui_widgets::{Change, Commit, OnChange, To};
/// # kui_core::state! { struct Prefs { sounds: Local<bool>, saves: Local<u32> } }
/// # fn save(prefs: &mut Prefs, marks: &mut Marks) {
/// #     prefs.saves.edit(marks, |n| *n += 1);
/// # }
/// # fn set(cx: &mut ActionCx<'_>, st: StateId<Prefs>, (): (), on: bool) {
/// #     let _ = cx.update(st, |prefs, marks| prefs.sounds.set(marks, on));
/// # }
/// /// A control's change seat, as a checkbox's `.then` is.
/// fn then<C: OnChange<bool>>(on: C) -> C {
///     on
/// }
/// fn ended(_: &mut ActionCx<'_>, _: StateId<Prefs>, (): (), _: Commit<bool>) {}
/// fn wire(st: StateId<Prefs>) {
///     let _ = then(Action::new(st, (), ended));
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot take a change of `{T}`",
    label = "what the control does with a change",
    note = "`Action::new` takes a reducer of `Change<{T}>`; `Action::on` and `Action::with` ignore the change; `To(Action::new(..))` hands the new value alone"
)]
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
///
/// ```
/// # use kui_core::cells::{Latest, Local};
/// # use kui_core::phase::StateId;
/// # use kui_widgets::Checkbox;
/// # kui_core::state! { struct Prefs { sounds: Local<bool>, synced: Latest<bool> } }
/// fn wire(st: StateId<Prefs>) {
///     let _ = Checkbox::bind(Prefs::sounds(st));
/// }
/// ```
///
/// A worker's cell does not bind:
///
/// ```compile_fail,E0277
/// # use kui_core::cells::{Latest, Local};
/// # use kui_core::phase::StateId;
/// # use kui_widgets::Checkbox;
/// # kui_core::state! { struct Prefs { sounds: Local<bool>, synced: Latest<bool> } }
/// fn wire(st: StateId<Prefs>) {
///     let _ = Checkbox::bind(Prefs::synced(st));
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot bind a `{T}`",
    label = "a bound control's lens",
    note = "`bind` takes a lens on a `Local` cell of `{T}` (a `Lens`, or a `LensAtMut` for an element of an array); a worker's `Latest` or a `Shared` takes `::of(source, action)`"
)]
pub trait Bind<T: Copy>: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// What the control reads: the lens itself, or the element's
    /// read-only [`LensAt`].
    type Read: ValueSource<T>;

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

/// What a gesture asked for: the value when it began, and the last value
/// the control asked for when it ended.
///
/// A control whose input is a gesture hands one through its [`OnCommit`]
/// when the gesture ends, after the [`Change`]s of each move or step: the
/// slider at its release, the stepper at the end of a press, and the
/// number field at its submit or blur will. One commit is one undo step: a
/// control that has an `on_commit` fires it for every change the user
/// makes, a single click or key included, so undo listens there (and, on a
/// control without one, to its changes).
///
/// - `from` is the source's value when the gesture began, or the `to` of
///   the control's last commit if that came later, so two commits chain.
/// - `to` is the last value the control asked for, as [`Change::to`] is:
///   over a cell the app writes later (a worker's), it is what the user
///   chose, not what the cell held at the end.
/// - The two differ: a gesture that ends where it began commits nothing.
/// - A gesture cut short by the control's removal commits nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Commit<T> {
    /// The value when the gesture began, or at the control's last commit.
    pub from: T,
    /// The last value the control asked for.
    pub to: T,
}

/// What a control does when a gesture ends ([`Commit`]).
///
/// Implemented for `()` (nothing), `Option<A>` (`A`'s, if any), `(A, B)`
/// (both, in order), an [`Action`] fired with the [`Commit`], so its
/// reducer has both ends (undo needs them), and [`To`], which fires an
/// action with the new value alone. [`Action::on`] and [`Action::with`]
/// fire with the commit and ignore it.
///
/// ```
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Action, ActionCx, Marks, StateId};
/// # use kui_widgets::{Change, Commit, OnCommit, To};
/// # kui_core::state! { struct Volume { level: Local<f32>, saves: Local<u32> } }
/// # fn save(volume: &mut Volume, marks: &mut Marks) {
/// #     volume.saves.edit(marks, |n| *n += 1);
/// # }
/// # fn set(cx: &mut ActionCx<'_>, st: StateId<Volume>, (): (), to: f32) {
/// #     let _ = cx.update(st, |volume, marks| volume.level.set(marks, to));
/// # }
/// /// A control's commit seat, as a slider's `on_commit` is.
/// fn on_commit<C: OnCommit<f32>>(on: C) -> C {
///     on
/// }
/// fn dragged(cx: &mut ActionCx<'_>, st: StateId<Volume>, (): (), c: Commit<f32>) {
///     let _ = cx.update(st, |volume, marks| volume.level.set(marks, c.to));
/// }
/// fn wire(st: StateId<Volume>) {
///     let _ = on_commit(Action::new(st, (), dragged));
///     let _ = on_commit(Action::on(st, save));
///     let _ = on_commit(To(Action::new(st, (), set)));
/// }
/// ```
///
/// A reducer of a [`Change`] does not fit: undo needs the gesture's
/// start, which the change of one move does not carry.
///
/// ```compile_fail,E0277
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Action, ActionCx, Marks, StateId};
/// # use kui_widgets::{Change, Commit, OnCommit, To};
/// # kui_core::state! { struct Volume { level: Local<f32>, saves: Local<u32> } }
/// # fn save(volume: &mut Volume, marks: &mut Marks) {
/// #     volume.saves.edit(marks, |n| *n += 1);
/// # }
/// # fn set(cx: &mut ActionCx<'_>, st: StateId<Volume>, (): (), to: f32) {
/// #     let _ = cx.update(st, |volume, marks| volume.level.set(marks, to));
/// # }
/// /// A control's commit seat, as a slider's `on_commit` is.
/// fn on_commit<C: OnCommit<f32>>(on: C) -> C {
///     on
/// }
/// fn moved(_: &mut ActionCx<'_>, _: StateId<Volume>, (): (), _: Change<f32>) {}
/// fn wire(st: StateId<Volume>) {
///     let _ = on_commit(Action::new(st, (), moved));
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot run when a gesture over `{T}` ends",
    label = "what the control does at a commit",
    note = "`Action::new` takes a reducer of `Commit<{T}>`; `Action::on` and `Action::with` ignore the ends; `To(Action::new(..))` hands the new value alone"
)]
pub trait OnCommit<T: Copy>: Copy + PartialEq + Send + 'static {
    /// Act on `commit` through the window's lease, in the input's handler.
    fn commit(&self, lease: &mut Lease<'_>, commit: Commit<T>);
}

impl<T: Copy> OnCommit<T> for () {
    #[inline]
    fn commit(&self, _lease: &mut Lease<'_>, _commit: Commit<T>) {}
}

impl<T: Copy, A: OnCommit<T>> OnCommit<T> for Option<A> {
    #[inline]
    fn commit(&self, lease: &mut Lease<'_>, commit: Commit<T>) {
        if let Some(on) = self {
            on.commit(lease, commit);
        }
    }
}

impl<T: Copy, A: OnCommit<T>, B: OnCommit<T>> OnCommit<T> for (A, B) {
    #[inline]
    fn commit(&self, lease: &mut Lease<'_>, commit: Commit<T>) {
        self.0.commit(lease, commit);
        self.1.commit(lease, commit);
    }
}

// One `Action` form, as for `OnChange`: a second leaves `Action::on`'s
// argument type open. The guard is the inference itself: the doctest above
// and `tests/value.rs`'s `every_action_form_fits_each_seat` take
// `Action::on` with no type written, and stop compiling if a second form
// lands. No compile_fail doctest shows it: a doctest is another crate, so
// the impl it would add fails on the orphan rule (E0117) instead.
impl<S, M, T> OnCommit<T> for Action<S, M, Commit<T>>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + Send + 'static,
{
    #[inline]
    fn commit(&self, lease: &mut Lease<'_>, commit: Commit<T>) {
        lease.fire(self, commit);
    }
}

/// Fires an [`Action`] with the new value alone.
///
/// The reducer of `To(Action::new(state, message, set))` takes a `T`, not
/// a [`Change`] or a [`Commit`]. It carries no old value, so it never
/// records an undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct To<A>(pub A);

impl<S, M, T> OnChange<T> for To<Action<S, M, T>>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + Send + 'static,
{
    #[inline]
    fn change(&self, lease: &mut Lease<'_>, change: Change<T>) {
        lease.fire(&self.0, change.to);
    }
}

impl<S, M, T> OnCommit<T> for To<Action<S, M, T>>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + Send + 'static,
{
    #[inline]
    fn commit(&self, lease: &mut Lease<'_>, commit: Commit<T>) {
        lease.fire(&self.0, commit.to);
    }
}

mod source {
    /// Only the crate's sources read a value.
    pub trait Sealed {}
}

/// A value a control reads in Paint: a constant, a lens on a cell (a
/// [`Lens`], [`LensAt`] or [`LensAtMut`] over a `Local`, `Latest` or
/// `Shared`), or a [`Memo`]. Sealed.
///
/// Read in Paint only, so a change of the value costs its reader one
/// Paint and lays nothing out (a Semantics read joins it when
/// accessibility lands; the trait is sealed, so that breaks nothing). A
/// control that only shows the value (a progress bar) takes this; one that
/// takes input takes a [`ValueSource`], which can also be read in a
/// handler. A Paint read of a lens or memo whose state was removed panics,
/// as [`Rd::field`] does: a view drops its control in the frame it removes
/// the state.
///
/// ```
/// # use kui_core::phase::Memo;
/// # use kui_widgets::ReadSource;
/// /// A control that only shows its value, as a progress bar does.
/// fn bar<V: ReadSource<f32>>(value: V) -> V {
///     value
/// }
/// fn wire(level: Memo<f32>) {
///     let _ = bar(level);
///     let _ = bar(0.5);
/// }
/// ```
///
/// A [`Memo`] only shows: a control that takes input refuses it.
///
/// ```compile_fail,E0277
/// # use kui_core::phase::Memo;
/// # use kui_widgets::ValueSource;
/// /// A control's value seat, as a slider's is.
/// fn slider<V: ValueSource<f32>>(value: V) -> V {
///     value
/// }
/// fn wire(level: Memo<f32>) {
///     let _ = slider(level);
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a source of `{T}`",
    label = "a value this control reads",
    note = "a source is a constant (`bool`, `u8`, `u32`, `i32`, `f32` or `Fixed`), a lens (`Lens`, `LensAt` or `LensAtMut`) on a `Local`, `Latest` or `Shared` cell of `{T}`, or a `Memo<{T}>`; `()` stands for `false` or an empty mask only"
)]
pub trait ReadSource<T: Copy>: source::Sealed + Copy + PartialEq + Send + 'static {
    /// Tracked read in Paint.
    #[doc(hidden)]
    fn read_value(self, rd: &Rd<'_, lane::Paint>) -> T;
}

/// A value a control reads in Paint and peeks in its input handlers: a
/// constant, or a lens on a `Local`, `Latest` or `Shared` cell. Sealed.
///
/// `()` stands for `false` (a `bool`) or an empty mask (a `u32`) only. A
/// [`Memo`] is not one: it has no untracked read for a handler.
///
/// ```
/// # use kui_widgets::ValueSource;
/// /// A control's value seat, as a slider's is.
/// fn slider<V: ValueSource<f32>>(value: V) -> V {
///     value
/// }
/// let _ = slider(0.5_f32);
/// let _ = slider(0.5);
/// ```
///
/// `()` is no number: a slider over nothing does not compile.
///
/// ```compile_fail,E0277
/// # use kui_widgets::ValueSource;
/// /// A control's value seat, as a slider's is.
/// fn slider<V: ValueSource<f32>>(value: V) -> V {
///     value
/// }
/// let _ = slider(());
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a source of `{T}` a control can take input from",
    label = "a value this control reads",
    note = "a source is a constant (`bool`, `u8`, `u32`, `i32`, `f32` or `Fixed`) or a lens (`Lens`, `LensAt` or `LensAtMut`) on a `Local`, `Latest` or `Shared` cell of `{T}`; a `Memo` only shows; `()` stands for `false` or an empty mask only"
)]
pub trait ValueSource<T: Copy>: ReadSource<T> {
    /// Untracked read in an input handler or a cursor query: `None` when
    /// its state is gone, and the control then asks for nothing.
    #[doc(hidden)]
    fn peek_value(self, lease: &Lease<'_>) -> Option<T>;
}

impl source::Sealed for () {}

impl ReadSource<bool> for () {
    #[inline]
    fn read_value(self, _rd: &Rd<'_, lane::Paint>) -> bool {
        false
    }
}

impl ValueSource<bool> for () {
    #[inline]
    fn peek_value(self, _lease: &Lease<'_>) -> Option<bool> {
        Some(false)
    }
}

impl ReadSource<u32> for () {
    #[inline]
    fn read_value(self, _rd: &Rd<'_, lane::Paint>) -> u32 {
        0
    }
}

impl ValueSource<u32> for () {
    #[inline]
    fn peek_value(self, _lease: &Lease<'_>) -> Option<u32> {
        Some(0)
    }
}

/// A constant source of each value type a control takes.
macro_rules! constant_sources {
    ($($t:ty),* $(,)?) => {$(
        impl source::Sealed for $t {}

        impl ReadSource<$t> for $t {
            #[inline]
            fn read_value(self, _rd: &Rd<'_, lane::Paint>) -> $t {
                self
            }
        }

        impl ValueSource<$t> for $t {
            #[inline]
            fn peek_value(self, _lease: &Lease<'_>) -> Option<$t> {
                Some(self)
            }
        }
    )*};
}

constant_sources!(bool, u8, u32, i32, f32, Fixed);

impl<S, C> source::Sealed for Lens<S, C> {}
impl<S, C> source::Sealed for LensAt<S, C> {}
impl<S, C> source::Sealed for LensAtMut<S, C> {}

impl<S: State, C: CopyCell<T>, T: Copy> ReadSource<T> for Lens<S, C> {
    #[inline]
    fn read_value(self, rd: &Rd<'_, lane::Paint>) -> T {
        rd.field(self).read(rd)
    }
}

impl<S: State, C: CopyCell<T>, T: Copy> ValueSource<T> for Lens<S, C> {
    #[inline]
    fn peek_value(self, lease: &Lease<'_>) -> Option<T> {
        lease.state(self.state()).map(|s| self.get(s).peek(lease))
    }
}

impl<S: State, C: CopyCell<T>, T: Copy> ReadSource<T> for LensAt<S, C> {
    #[inline]
    fn read_value(self, rd: &Rd<'_, lane::Paint>) -> T {
        rd.field_at(self).read(rd)
    }
}

impl<S: State, C: CopyCell<T>, T: Copy> ValueSource<T> for LensAt<S, C> {
    #[inline]
    fn peek_value(self, lease: &Lease<'_>) -> Option<T> {
        lease.state(self.state()).map(|s| self.get(s).peek(lease))
    }
}

impl<S: State, C: CopyCell<T>, T: Copy> ReadSource<T> for LensAtMut<S, C> {
    #[inline]
    fn read_value(self, rd: &Rd<'_, lane::Paint>) -> T {
        // Through the element's own read-only lens (`LensAtMut::read`,
        // inherent).
        rd.field_at(LensAtMut::read(self)).read(rd)
    }
}

impl<S: State, C: CopyCell<T>, T: Copy> ValueSource<T> for LensAtMut<S, C> {
    #[inline]
    fn peek_value(self, lease: &Lease<'_>) -> Option<T> {
        lease.state(self.state()).map(|s| self.get(s).peek(lease))
    }
}

impl<T> source::Sealed for Memo<T> {}

impl<T: Copy + Send + 'static> ReadSource<T> for Memo<T> {
    #[inline]
    fn read_value(self, rd: &Rd<'_, lane::Paint>) -> T {
        *rd.memo(&self)
    }
}

/// A gesture's two ends, kept by a control between its press (or focus)
/// and its commit, so every gesture control follows [`Commit`]'s rules
/// alike (the slider, the stepper and the number field will keep one).
///
/// A control calls [`Self::end`] or [`Self::revert`] on every way out of a
/// gesture: the release, the blur, a pointer lost, Escape. One left under
/// way makes the next press its continuation, with the old start. A
/// control never asks for NaN: a NaN end differs from every value, so it
/// would always commit.
#[derive(Debug)]
pub(crate) struct Gesture<T> {
    /// Under way: where it began (or its last commit's `to`), and the last
    /// value the control asked for in it, if any. `None` between gestures,
    /// so an ask outside one has nowhere to go.
    on: Option<(T, Option<T>)>,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the slider and the stepper keep one")
)]
impl<T: Copy + PartialEq> Gesture<T> {
    /// None under way.
    pub(crate) const fn new() -> Self {
        Self { on: None }
    }

    /// A gesture begins with its source at `value` (the press, the
    /// focus). One under way keeps both its ends.
    pub(crate) fn begin(&mut self, value: T) {
        if self.on.is_none() {
            self.on = Some((value, None));
        }
    }

    /// The control asked for `to`; outside a gesture, nothing.
    pub(crate) fn ask(&mut self, to: T) {
        if let Some((_, asked)) = &mut self.on {
            *asked = Some(to);
        }
    }

    /// A commit that keeps the gesture going (Enter in a field that keeps
    /// the focus): the commit, when what was asked differs from the start;
    /// the next one then starts from its `to`.
    pub(crate) fn commit(&mut self) -> Option<Commit<T>> {
        let (from, asked) = self.on.as_mut()?;
        let to = asked.take()?;
        let start = *from;
        (start != to).then(|| {
            *from = to;
            Commit { from: start, to }
        })
    }

    /// The gesture ends, and commits (the release, the blur, and
    /// `Event::Cancel`, which keeps the value): its commit, if any. None is
    /// under way after.
    pub(crate) fn end(&mut self) -> Option<Commit<T>> {
        let commit = self.commit();
        self.on = None;
        commit
    }

    /// The gesture is dropped with no commit (Escape): its start, which
    /// the control asks for back with a [`Change`], or `None` if none was
    /// under way. Not `Event::Cancel`, which commits through
    /// [`Self::end`].
    pub(crate) fn revert(&mut self) -> Option<T> {
        self.on.take().map(|(from, _)| from)
    }
}

#[cfg(test)]
mod tests {
    use super::{Commit, Gesture};

    /// A gesture that ends where it began commits nothing, also after
    /// asking for other values on the way.
    #[test]
    fn equal_ends_commit_nothing() {
        let mut g = Gesture::new();
        g.begin(1);
        g.ask(4);
        g.ask(1);
        assert_eq!(g.end(), None);
    }

    /// A commit that keeps the gesture going re-bases it: the next commit
    /// starts from its `to`, so two commits chain and never repeat a step.
    #[test]
    fn two_commits_chain() {
        let mut g = Gesture::new();
        g.begin(1);
        g.ask(2);
        assert_eq!(g.commit(), Some(Commit { from: 1, to: 2 }));
        assert_eq!(g.commit(), None, "nothing asked since");
        g.ask(3);
        assert_eq!(g.end(), Some(Commit { from: 2, to: 3 }));
        assert_eq!(g.end(), None, "none under way");
    }

    /// A begin while a gesture is under way (a second press before the
    /// release, as a source that refused the moves still reads its start)
    /// keeps both its ends: the start, and what was asked.
    #[test]
    fn a_second_begin_keeps_both_ends() {
        let mut g = Gesture::new();
        g.begin(1);
        g.ask(5);
        g.begin(9);
        assert_eq!(g.end(), Some(Commit { from: 1, to: 5 }));
    }

    /// A reverted gesture commits nothing and hands back its start, or its
    /// last commit's `to` after one; with none under way, nothing. An ask
    /// outside a gesture is not kept.
    #[test]
    fn revert_hands_back_the_start_and_stray_asks_are_dropped() {
        let mut g = Gesture::new();
        g.begin(1);
        g.ask(2);
        assert_eq!(g.revert(), Some(1), "the start");
        assert_eq!(g.end(), None, "none under way");
        assert_eq!(g.revert(), None);
        g.begin(1);
        g.ask(2);
        assert_eq!(g.commit(), Some(Commit { from: 1, to: 2 }));
        g.ask(3);
        assert_eq!(g.revert(), Some(2), "the last commit's `to`");
        g.ask(4);
        g.begin(1);
        assert_eq!(g.end(), None, "the stray ask was not kept");
    }
}
