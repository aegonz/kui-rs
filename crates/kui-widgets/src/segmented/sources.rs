//! Sealed cell, state-store, and callback traits for [`super::Segmented`] and
//! [`super::Hint`].
//!
//! Every cell source accepts both [`Lens`] and [`LensAt`] over [`Local`],
//! [`Latest`], and [`Shared`], matching [`crate::Label::of`] so owner-window
//! and secondary-window mirror cells bind without widget changes (`RD:138`).

use kui_core::cells::{Latest, Local, Shared, Words};
use kui_core::phase::{
    Action, EventCx, Lease, Lens, LensAt, LensAtMut, Marks, PlaceCx, Rd, State, StateId, lane,
};

use crate::label::LabelSource;

use super::group::Seg;
use super::hint::Hint;
use super::{FocusState, InlineList, SegmentedState, SlotLayout, StripAnchor, StripWindow};

mod sealed {
    pub trait Sealed {}
}

/// A copyable cell field (`Local<T>`, `Latest<T>`, or `Shared<T>`) readable
/// tracked in phases and untracked in event handlers. Sealed.
pub trait CopyCell<T: Copy>: sealed::Sealed + 'static {
    /// Tracked read in phase lane `L`.
    #[doc(hidden)]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> T;

    /// Untracked read in an input handler or cursor query.
    #[doc(hidden)]
    fn peek(&self, lease: &Lease<'_>) -> T;
}

impl<T: Copy + 'static> sealed::Sealed for Local<T> {}
impl<T: Copy + 'static> CopyCell<T> for Local<T> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> T {
        *rd.local(self)
    }

    #[inline]
    fn peek(&self, lease: &Lease<'_>) -> T {
        *self.get(lease)
    }
}

impl<T: Copy + Words + 'static> sealed::Sealed for Latest<T> {}
impl<T: Copy + Words + 'static> CopyCell<T> for Latest<T> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> T {
        rd.latest(self)
    }

    #[inline]
    fn peek(&self, lease: &Lease<'_>) -> T {
        self.get(lease)
    }
}

impl<T: Copy + Send + Sync + 'static> sealed::Sealed for Shared<T> {}
impl<T: Copy + Send + Sync + 'static> CopyCell<T> for Shared<T> {
    #[inline]
    fn read<L: lane::Lane>(&self, rd: &Rd<'_, L>) -> T {
        *rd.shared(self)
    }

    #[inline]
    fn peek(&self, lease: &Lease<'_>) -> T {
        *self.get(lease)
    }
}

/// A source for [`super::Segmented`]'s active selection index: `()` (none, for
/// momentary controls), a [`Lens`], or a [`LensAt`] over a `u8` cell. Sealed.
pub trait IndexSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Read the active index (`None` when unbound).
    #[doc(hidden)]
    fn read_index<L: lane::Lane>(self, rd: &Rd<'_, L>) -> Option<u8>;

    /// Untracked read of the active index for input handling.
    #[doc(hidden)]
    fn peek_index(self, lease: &Lease<'_>) -> Option<u8>;
}

impl sealed::Sealed for () {}
impl IndexSource for () {
    #[inline]
    fn read_index<L: lane::Lane>(self, _rd: &Rd<'_, L>) -> Option<u8> {
        None
    }

    #[inline]
    fn peek_index(self, _lease: &Lease<'_>) -> Option<u8> {
        None
    }
}

impl<S, C> sealed::Sealed for Lens<S, C> {}
impl<S, C> sealed::Sealed for LensAt<S, C> {}
impl<S, C> sealed::Sealed for LensAtMut<S, C> {}

impl<S: State, C: CopyCell<u8>> IndexSource for Lens<S, C> {
    #[inline]
    fn read_index<L: lane::Lane>(self, rd: &Rd<'_, L>) -> Option<u8> {
        Some(rd.field(self).read(rd))
    }

    #[inline]
    fn peek_index(self, lease: &Lease<'_>) -> Option<u8> {
        lease.state(self.state()).map(|s| self.get(s).peek(lease))
    }
}

impl<S: State, C: CopyCell<u8>> IndexSource for LensAt<S, C> {
    #[inline]
    fn read_index<L: lane::Lane>(self, rd: &Rd<'_, L>) -> Option<u8> {
        Some(rd.field_at(self).read(rd))
    }

    #[inline]
    fn peek_index(self, lease: &Lease<'_>) -> Option<u8> {
        lease.state(self.state()).map(|s| self.get(s).peek(lease))
    }
}

/// A source for [`super::Segmented::count_of`]: `()` (static slice length),
/// [`Lens`], or [`LensAt`] over a `u8` cell. Sealed.
pub trait CountSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Read the active preset count (`None` means use the static slice length).
    #[doc(hidden)]
    fn read_count<L: lane::Lane>(self, rd: &Rd<'_, L>) -> Option<u8>;

    /// Untracked read of the active preset count for input handling.
    #[doc(hidden)]
    fn peek_count(self, lease: &Lease<'_>) -> Option<u8>;
}

impl CountSource for () {
    #[inline]
    fn read_count<L: lane::Lane>(self, _rd: &Rd<'_, L>) -> Option<u8> {
        None
    }

    #[inline]
    fn peek_count(self, _lease: &Lease<'_>) -> Option<u8> {
        None
    }
}

impl<S: State, C: CopyCell<u8>> CountSource for Lens<S, C> {
    #[inline]
    fn read_count<L: lane::Lane>(self, rd: &Rd<'_, L>) -> Option<u8> {
        Some(rd.field(self).read(rd))
    }

    #[inline]
    fn peek_count(self, lease: &Lease<'_>) -> Option<u8> {
        lease.state(self.state()).map(|s| self.get(s).peek(lease))
    }
}

impl<S: State, C: CopyCell<u8>> CountSource for LensAt<S, C> {
    #[inline]
    fn read_count<L: lane::Lane>(self, rd: &Rd<'_, L>) -> Option<u8> {
        Some(rd.field_at(self).read(rd))
    }

    #[inline]
    fn peek_count(self, lease: &Lease<'_>) -> Option<u8> {
        lease.state(self.state()).map(|s| self.get(s).peek(lease))
    }
}

/// A source for a 32-bit per-segment bitmask.
///
/// Accepts `()` (all clear), static `u32`, [`Lens`], or [`LensAt`] over a
/// `u32` cell for [`super::Segmented::blocked`] and
/// [`super::Segmented::disabled`]. Read in Paint and input handlers only.
/// Sealed.
pub trait MaskSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Read the bitmask in `Paint`.
    #[doc(hidden)]
    fn read_mask(self, rd: &Rd<'_, lane::Paint>) -> u32;

    /// Untracked read of the bitmask in an input handler or cursor query.
    #[doc(hidden)]
    fn peek_mask(self, lease: &Lease<'_>) -> u32;
}

impl MaskSource for () {
    #[inline]
    fn read_mask(self, _rd: &Rd<'_, lane::Paint>) -> u32 {
        0
    }

    #[inline]
    fn peek_mask(self, _lease: &Lease<'_>) -> u32 {
        0
    }
}

impl sealed::Sealed for u32 {}
impl MaskSource for u32 {
    #[inline]
    fn read_mask(self, _rd: &Rd<'_, lane::Paint>) -> u32 {
        self
    }

    #[inline]
    fn peek_mask(self, _lease: &Lease<'_>) -> u32 {
        self
    }
}

impl<S: State, C: CopyCell<u32>> MaskSource for Lens<S, C> {
    #[inline]
    fn read_mask(self, rd: &Rd<'_, lane::Paint>) -> u32 {
        rd.field(self).read(rd)
    }

    #[inline]
    fn peek_mask(self, lease: &Lease<'_>) -> u32 {
        lease
            .state(self.state())
            .map_or(0, |s| self.get(s).peek(lease))
    }
}

impl<S: State, C: CopyCell<u32>> MaskSource for LensAt<S, C> {
    #[inline]
    fn read_mask(self, rd: &Rd<'_, lane::Paint>) -> u32 {
        rd.field_at(self).read(rd)
    }

    #[inline]
    fn peek_mask(self, lease: &Lease<'_>) -> u32 {
        lease
            .state(self.state())
            .map_or(0, |s| self.get(s).peek(lease))
    }
}

/// A boolean source read in `Paint` (and peeked untracked in input handlers).
///
/// Used by [`super::Hint::disabled`], [`crate::Button::staged`],
/// [`crate::Button::blocked`], [`crate::Toggle::blocked`],
/// [`crate::ActionPad::blocked`], [`crate::NumField::blocked`], and
/// [`crate::NumField::stale`]: accepts `()` (`false`), static `bool`, [`Lens`],
/// or [`LensAt`] over a `bool` cell (`Local`, `Latest`, or `Shared`). Sealed.
pub trait BoolSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Read the boolean in `Paint`.
    #[doc(hidden)]
    fn read_bool(self, rd: &Rd<'_, lane::Paint>) -> bool;

    /// Untracked read of the boolean for input handling.
    #[doc(hidden)]
    fn peek_bool(self, lease: &Lease<'_>) -> bool;
}

impl BoolSource for () {
    #[inline]
    fn read_bool(self, _rd: &Rd<'_, lane::Paint>) -> bool {
        false
    }

    #[inline]
    fn peek_bool(self, _lease: &Lease<'_>) -> bool {
        false
    }
}

impl sealed::Sealed for bool {}
impl BoolSource for bool {
    #[inline]
    fn read_bool(self, _rd: &Rd<'_, lane::Paint>) -> bool {
        self
    }

    #[inline]
    fn peek_bool(self, _lease: &Lease<'_>) -> bool {
        self
    }
}

impl<S: State, C: CopyCell<bool>> BoolSource for Lens<S, C> {
    #[inline]
    fn read_bool(self, rd: &Rd<'_, lane::Paint>) -> bool {
        rd.field(self).read(rd)
    }

    #[inline]
    fn peek_bool(self, lease: &Lease<'_>) -> bool {
        lease
            .state(self.state())
            .is_some_and(|s| self.get(s).peek(lease))
    }
}

impl<S: State, C: CopyCell<bool>> BoolSource for LensAt<S, C> {
    #[inline]
    fn read_bool(self, rd: &Rd<'_, lane::Paint>) -> bool {
        rd.field_at(self).read(rd)
    }

    #[inline]
    fn peek_bool(self, lease: &Lease<'_>) -> bool {
        lease
            .state(self.state())
            .is_some_and(|s| self.get(s).peek(lease))
    }
}

/// What a [`super::Segmented`] runs when a segment is activated (clicked or
/// selected by keyboard): `()` (no-op), [`Action<S, M, u8>`], or `Option<A>`.
pub trait OnSelect: Copy + PartialEq + Send + 'static {
    /// Fire the selection handler with `index` through `lease`.
    fn select(&self, lease: &mut Lease<'_>, index: u8);
}

impl OnSelect for () {
    #[inline]
    fn select(&self, _lease: &mut Lease<'_>, _index: u8) {}
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> OnSelect for Action<S, M, u8> {
    #[inline]
    fn select(&self, lease: &mut Lease<'_>, index: u8) {
        lease.fire(self, index);
    }
}

impl<A: OnSelect> OnSelect for Option<A> {
    #[inline]
    fn select(&self, lease: &mut Lease<'_>, index: u8) {
        if let Some(action) = self {
            action.select(lease, index);
        }
    }
}

/// Where a [`super::Segmented`] stores its per-slot layout and focus cells.
///
/// Implemented for a standalone [`StateId<SegmentedState>`], a [`Lens`] into
/// an enclosing `state!` struct, and a [`LensAtMut`] into an array of
/// [`SegmentedState`]s. Sealed.
pub trait SegmentedStore: sealed::Sealed + Copy + PartialEq + Send + 'static {
    #[doc(hidden)]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, slot: usize) -> SlotLayout;

    #[doc(hidden)]
    fn read_focus(self, rd: &Rd<'_, lane::Paint>) -> FocusState;

    #[doc(hidden)]
    fn peek_focus(self, lease: &Lease<'_>) -> FocusState;

    #[doc(hidden)]
    fn read_strip_anchor(self, rd: &Rd<'_, lane::Measure>) -> StripAnchor;

    #[doc(hidden)]
    fn read_strip_window(self, rd: &Rd<'_, lane::Paint>) -> StripWindow;

    #[doc(hidden)]
    fn peek_strip_window(self, lease: &Lease<'_>) -> StripWindow;

    #[doc(hidden)]
    fn write_in_place(
        self,
        cx: &mut PlaceCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks) + Send + 'static,
    );

    #[doc(hidden)]
    fn write_in_event(
        self,
        cx: &mut EventCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks),
    );
}

impl sealed::Sealed for StateId<SegmentedState> {}
impl SegmentedStore for StateId<SegmentedState> {
    #[inline]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, slot: usize) -> SlotLayout {
        *rd.local(&rd.state(self).slots[slot])
    }

    #[inline]
    fn read_focus(self, rd: &Rd<'_, lane::Paint>) -> FocusState {
        *rd.local(&rd.state(self).focus)
    }

    #[inline]
    fn peek_focus(self, lease: &Lease<'_>) -> FocusState {
        lease
            .state(self)
            .map_or(FocusState::default(), |st| *st.focus.get(lease))
    }

    #[inline]
    fn read_strip_anchor(self, rd: &Rd<'_, lane::Measure>) -> StripAnchor {
        *rd.local(&rd.state(self).strip_anchor)
    }

    #[inline]
    fn read_strip_window(self, rd: &Rd<'_, lane::Paint>) -> StripWindow {
        *rd.local(&rd.state(self).strip_window)
    }

    #[inline]
    fn peek_strip_window(self, lease: &Lease<'_>) -> StripWindow {
        lease
            .state(self)
            .map_or(StripWindow::default(), |st| *st.strip_window.get(lease))
    }

    #[inline]
    fn write_in_place(
        self,
        cx: &mut PlaceCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks) + Send + 'static,
    ) {
        cx.update(self, write);
    }

    #[inline]
    fn write_in_event(
        self,
        cx: &mut EventCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks),
    ) {
        cx.update(self, write);
    }
}

impl<S: State> SegmentedStore for Lens<S, SegmentedState> {
    #[inline]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, slot: usize) -> SlotLayout {
        *rd.local(&rd.field(self).slots[slot])
    }

    #[inline]
    fn read_focus(self, rd: &Rd<'_, lane::Paint>) -> FocusState {
        *rd.local(&rd.field(self).focus)
    }

    #[inline]
    fn peek_focus(self, lease: &Lease<'_>) -> FocusState {
        lease
            .state(self.state())
            .map_or(FocusState::default(), |s| *self.get(s).focus.get(lease))
    }

    #[inline]
    fn read_strip_anchor(self, rd: &Rd<'_, lane::Measure>) -> StripAnchor {
        *rd.local(&rd.field(self).strip_anchor)
    }

    #[inline]
    fn read_strip_window(self, rd: &Rd<'_, lane::Paint>) -> StripWindow {
        *rd.local(&rd.field(self).strip_window)
    }

    #[inline]
    fn peek_strip_window(self, lease: &Lease<'_>) -> StripWindow {
        lease
            .state(self.state())
            .map_or(StripWindow::default(), |s| {
                *self.get(s).strip_window.get(lease)
            })
    }

    #[inline]
    fn write_in_place(
        self,
        cx: &mut PlaceCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks) + Send + 'static,
    ) {
        cx.update(self.state(), move |s, marks| write(self.get_mut(s), marks));
    }

    #[inline]
    fn write_in_event(
        self,
        cx: &mut EventCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks),
    ) {
        cx.update(self.state(), |s, marks| write(self.get_mut(s), marks));
    }
}

impl<S: State> SegmentedStore for LensAtMut<S, SegmentedState> {
    #[inline]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, slot: usize) -> SlotLayout {
        *rd.local(&rd.field_at(self.read()).slots[slot])
    }

    #[inline]
    fn read_focus(self, rd: &Rd<'_, lane::Paint>) -> FocusState {
        *rd.local(&rd.field_at(self.read()).focus)
    }

    #[inline]
    fn peek_focus(self, lease: &Lease<'_>) -> FocusState {
        lease
            .state(self.state())
            .map_or(FocusState::default(), |s| *self.get(s).focus.get(lease))
    }

    #[inline]
    fn read_strip_anchor(self, rd: &Rd<'_, lane::Measure>) -> StripAnchor {
        *rd.local(&rd.field_at(self.read()).strip_anchor)
    }

    #[inline]
    fn read_strip_window(self, rd: &Rd<'_, lane::Paint>) -> StripWindow {
        *rd.local(&rd.field_at(self.read()).strip_window)
    }

    #[inline]
    fn peek_strip_window(self, lease: &Lease<'_>) -> StripWindow {
        lease
            .state(self.state())
            .map_or(StripWindow::default(), |s| {
                *self.get(s).strip_window.get(lease)
            })
    }

    #[inline]
    fn write_in_place(
        self,
        cx: &mut PlaceCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks) + Send + 'static,
    ) {
        cx.update(self.state(), move |s, marks| write(self.get_mut(s), marks));
    }

    #[inline]
    fn write_in_event(
        self,
        cx: &mut EventCx<'_>,
        write: impl FnOnce(&mut SegmentedState, &mut Marks),
    ) {
        cx.update(self.state(), |s, marks| write(self.get_mut(s), marks));
    }
}

/// Optional trailing custom segment carried by [`super::Segmented::custom`]:
/// `()` (absent) or [`Seg<L>`]. Sealed.
pub trait CustomSeg: sealed::Sealed + PartialEq + Send + 'static {
    /// Whether a custom segment is configured.
    const PRESENT: bool;

    /// Label source type for the mounted custom segment.
    type Label: LabelSource + Clone;

    /// Access the custom [`Seg`], when present.
    #[doc(hidden)]
    fn as_seg(&self) -> Option<&Seg<Self::Label>>;
}

impl CustomSeg for () {
    const PRESENT: bool = false;
    type Label = crate::text::Text;

    #[inline]
    fn as_seg(&self) -> Option<&Seg<Self::Label>> {
        None
    }
}

impl<L: LabelSource + Clone> sealed::Sealed for Seg<L> {}
impl<L: LabelSource + Clone> CustomSeg for Seg<L> {
    const PRESENT: bool = true;
    type Label = L;

    #[inline]
    fn as_seg(&self) -> Option<&Seg<Self::Label>> {
        Some(self)
    }
}

/// Optional hint keycap list attached via [`super::Segmented::hints`]: `()`
/// (no hints) or an inline list of [`Hint`]s. Sealed.
pub trait HintList: sealed::Sealed + PartialEq + Send + 'static {
    /// Hint text source.
    type Source: LabelSource + Clone;
    /// Hint disabled source.
    type Dis: BoolSource;

    /// Number of configured hints.
    #[doc(hidden)]
    fn len(&self) -> usize;

    /// Whether no hints are configured.
    #[doc(hidden)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Hint at segment `index`, if configured.
    #[doc(hidden)]
    fn get(&self, index: usize) -> Option<&Hint<Self::Source, Self::Dis>>;
}

impl HintList for () {
    type Source = crate::text::Text;
    type Dis = bool;

    #[inline]
    fn len(&self) -> usize {
        0
    }

    #[inline]
    fn get(&self, _index: usize) -> Option<&Hint<Self::Source, Self::Dis>> {
        None
    }
}

impl<S: LabelSource + Clone, D: BoolSource> sealed::Sealed for InlineList<Hint<S, D>> {}
impl<S: LabelSource + Clone, D: BoolSource> HintList for InlineList<Hint<S, D>> {
    type Source = S;
    type Dis = D;

    #[inline]
    fn len(&self) -> usize {
        InlineList::len(self)
    }

    #[inline]
    fn get(&self, index: usize) -> Option<&Hint<Self::Source, Self::Dis>> {
        InlineList::get(self, index)
    }
}
