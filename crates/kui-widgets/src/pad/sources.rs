//! Sealed reactive source, refusal, staging, store, and action traits for
//! [`super::ActionBay`], [`super::ActionPad`], and [`crate::Button`].
//!
//! Every source reads exclusively in `Paint` (never Build, Measure, or Place),
//! and accepts `Local` and `Shared` cells through [`Lens`] and [`LensAt`] so
//! owner and secondary-window mirrors bind without widget changes.

use std::time::Duration;

use kui_core::cells::{Local, Shared};
use kui_core::phase::{
    Action, Lease, Lens, LensAt, LensAtMut, Marks, PaintCx, PlaceCx, Rd, State as CoreState,
    StateId, lane,
};
use kui_core::time::FrameInstant;

use crate::label::LabelSource;
use crate::segmented::{BoolSource, CopyCell, Hint, InlineList};

use super::{ActionBayState, MAX_ACTION_PADS, PadSlot};

mod sealed {
    pub trait Sealed {}
}

/// Write a refusal timestamp `at` into a `Local<Option<FrameInstant>>` cell.
///
/// Convert `at` from an event or receive stamp via [`FrameInstant::from_input`].
/// Marks only `Paint` readers (`0` Build, `0` Measure, `0` Place).
pub fn refuse(cell: &mut Local<Option<FrameInstant>>, marks: &mut Marks, at: FrameInstant) {
    cell.set(marks, Some(at));
}

/// A cell holding an optional [`FrameInstant`] (`Local` or `Shared`), read in
/// `Paint` and peeked untracked in input handlers. Sealed.
pub trait InstantCell: sealed::Sealed + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_instant(&self, rd: &Rd<'_, lane::Paint>) -> Option<FrameInstant>;

    /// Untracked read in input handling.
    #[doc(hidden)]
    fn peek_instant(&self, lease: &Lease<'_>) -> Option<FrameInstant>;
}

impl sealed::Sealed for Local<Option<FrameInstant>> {}
impl InstantCell for Local<Option<FrameInstant>> {
    #[inline]
    fn read_instant(&self, rd: &Rd<'_, lane::Paint>) -> Option<FrameInstant> {
        *rd.local(self)
    }

    #[inline]
    fn peek_instant(&self, lease: &Lease<'_>) -> Option<FrameInstant> {
        *self.get(lease)
    }
}

impl sealed::Sealed for Shared<Option<FrameInstant>> {}
impl InstantCell for Shared<Option<FrameInstant>> {
    #[inline]
    fn read_instant(&self, rd: &Rd<'_, lane::Paint>) -> Option<FrameInstant> {
        *rd.shared(self)
    }

    #[inline]
    fn peek_instant(&self, lease: &Lease<'_>) -> Option<FrameInstant> {
        *self.get(lease)
    }
}

/// A source for an optional [`FrameInstant`] cell (`Option<FrameInstant>`,
/// [`Lens`], or [`LensAt`]). Sealed.
pub trait InstantSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_at(self, rd: &Rd<'_, lane::Paint>) -> Option<FrameInstant>;

    /// Untracked read in input handling.
    #[doc(hidden)]
    fn peek_at(self, lease: &Lease<'_>) -> Option<FrameInstant>;
}

impl sealed::Sealed for Option<FrameInstant> {}
impl InstantSource for Option<FrameInstant> {
    #[inline]
    fn read_at(self, _rd: &Rd<'_, lane::Paint>) -> Option<FrameInstant> {
        self
    }

    #[inline]
    fn peek_at(self, _lease: &Lease<'_>) -> Option<FrameInstant> {
        self
    }
}

impl<S, C> sealed::Sealed for Lens<S, C> {}
impl<S: CoreState, C: InstantCell> InstantSource for Lens<S, C> {
    #[inline]
    fn read_at(self, rd: &Rd<'_, lane::Paint>) -> Option<FrameInstant> {
        rd.field(self).read_instant(rd)
    }

    #[inline]
    fn peek_at(self, lease: &Lease<'_>) -> Option<FrameInstant> {
        lease
            .state(self.state())
            .and_then(|s| self.get(s).peek_instant(lease))
    }
}

impl<S, C> sealed::Sealed for LensAt<S, C> {}
impl<S: CoreState, C: InstantCell> InstantSource for LensAt<S, C> {
    #[inline]
    fn read_at(self, rd: &Rd<'_, lane::Paint>) -> Option<FrameInstant> {
        rd.field_at(self).read_instant(rd)
    }

    #[inline]
    fn peek_at(self, lease: &Lease<'_>) -> Option<FrameInstant> {
        lease
            .state(self.state())
            .and_then(|s| self.get(s).peek_instant(lease))
    }
}

/// A timestamp cell paired with an app-configured duration (used for timed
/// staging that ends and for refusal flashes).
///
/// Active in `Paint` while `cx.sample_time() < at + duration`, requesting
/// `cx.repaint_at(at + duration)` so the timed look clears in one Paint with `0`
/// Build/Measure/Place and no timer writing state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timed<Src> {
    /// Timestamp source (`Option<FrameInstant>`, `Lens`, or `LensAt`).
    pub source: Src,
    /// App-configured active duration (`Duration::ZERO` is never active).
    pub duration: Duration,
}

impl<Src> Timed<Src> {
    /// Pair `source` with app-configured active `duration`.
    #[must_use]
    pub const fn new(source: Src, duration: Duration) -> Self {
        Self { source, duration }
    }
}

impl<Src> sealed::Sealed for Timed<Src> {}

#[inline]
fn timed_active_paint(cx: &mut PaintCx<'_>, at: Option<FrameInstant>, duration: Duration) -> bool {
    if duration.is_zero() {
        return false;
    }
    let Some(at) = at else {
        return false;
    };
    let until = at + duration;
    if cx.sample_time() < until {
        cx.repaint_at(until);
        true
    } else {
        false
    }
}

#[inline]
fn timed_active_at(now: FrameInstant, at: Option<FrameInstant>, duration: Duration) -> bool {
    if duration.is_zero() {
        return false;
    }
    let Some(at) = at else {
        return false;
    };
    now < at + duration
}

/// A source for staged state (`State::Selected`), read in `Paint` only.
///
/// Accepts `()` (`false`), static `bool`, a `bool` cell lens (`Local`,
/// `Latest`, `Shared`), or a [`Timed`] `Option<FrameInstant>` cell lens with
/// a wake at its end. Sealed.
pub trait StagedSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Whether this source schedules a Paint wake via `cx.repaint_at`.
    #[doc(hidden)]
    const NEEDS_WAKE: bool;

    /// Read in `Paint`, arming `cx.repaint_at(staged_at + ttl)` when timed and
    /// active.
    #[doc(hidden)]
    fn read_staged(self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) -> bool;

    /// Untracked read at `now` for input handling.
    #[doc(hidden)]
    fn peek_staged(self, lease: &Lease<'_>, now: FrameInstant) -> bool;
}

impl sealed::Sealed for () {}
impl StagedSource for () {
    const NEEDS_WAKE: bool = false;

    #[inline]
    fn read_staged(self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) -> bool {
        false
    }

    #[inline]
    fn peek_staged(self, _lease: &Lease<'_>, _now: FrameInstant) -> bool {
        false
    }
}

impl sealed::Sealed for bool {}
impl StagedSource for bool {
    const NEEDS_WAKE: bool = false;

    #[inline]
    fn read_staged(self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) -> bool {
        self
    }

    #[inline]
    fn peek_staged(self, _lease: &Lease<'_>, _now: FrameInstant) -> bool {
        self
    }
}

impl<S: CoreState, C: CopyCell<bool>> StagedSource for Lens<S, C> {
    const NEEDS_WAKE: bool = false;

    #[inline]
    fn read_staged(self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) -> bool {
        self.read_bool(rd)
    }

    #[inline]
    fn peek_staged(self, lease: &Lease<'_>, _now: FrameInstant) -> bool {
        self.peek_bool(lease)
    }
}

impl<S: CoreState, C: CopyCell<bool>> StagedSource for LensAt<S, C> {
    const NEEDS_WAKE: bool = false;

    #[inline]
    fn read_staged(self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) -> bool {
        self.read_bool(rd)
    }

    #[inline]
    fn peek_staged(self, lease: &Lease<'_>, _now: FrameInstant) -> bool {
        self.peek_bool(lease)
    }
}

impl<Src: InstantSource> StagedSource for Timed<Src> {
    const NEEDS_WAKE: bool = true;

    #[inline]
    fn read_staged(self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) -> bool {
        timed_active_paint(cx, self.source.read_at(rd), self.duration)
    }

    #[inline]
    fn peek_staged(self, lease: &Lease<'_>, now: FrameInstant) -> bool {
        timed_active_at(now, self.source.peek_at(lease), self.duration)
    }
}

/// A source for [`super::ActionPad::refused`]: `()` (none) or [`Timed<Src>`]
/// reading `Option<FrameInstant>` and active for the app's `flash` duration.
/// Sealed.
pub trait RefusedSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Read in `Paint`, arming `cx.repaint_at(refused_at + flash)` while live.
    #[doc(hidden)]
    fn read_refused(self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) -> bool;

    /// Untracked read at `now` for input handling.
    #[doc(hidden)]
    fn peek_refused(self, lease: &Lease<'_>, now: FrameInstant) -> bool;
}

impl RefusedSource for () {
    #[inline]
    fn read_refused(self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) -> bool {
        false
    }

    #[inline]
    fn peek_refused(self, _lease: &Lease<'_>, _now: FrameInstant) -> bool {
        false
    }
}

impl<Src: InstantSource> RefusedSource for Timed<Src> {
    #[inline]
    fn read_refused(self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) -> bool {
        timed_active_paint(cx, self.source.read_at(rd), self.duration)
    }

    #[inline]
    fn peek_refused(self, lease: &Lease<'_>, now: FrameInstant) -> bool {
        timed_active_at(now, self.source.peek_at(lease), self.duration)
    }
}

/// What an [`super::ActionPad`] runs when activated.
///
/// Invoked on pointer click, hold completion, or key activation when
/// `.keys(true)`. Accepts `()` (no-op), [`Action<S, M, ()>`], or
/// [`Action<S, M, FrameInstant>`] (receiving the event's
/// [`FrameInstant::from_input`] stamp).
pub trait OnPress: Copy + PartialEq + Send + 'static {
    /// Fire the press handler through `lease` with event stamp `at`.
    fn press(&self, lease: &mut Lease<'_>, at: FrameInstant);
}

impl OnPress for () {
    #[inline]
    fn press(&self, _lease: &mut Lease<'_>, _at: FrameInstant) {}
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> OnPress for Action<S, M, ()> {
    #[inline]
    fn press(&self, lease: &mut Lease<'_>, _at: FrameInstant) {
        lease.fire(self, ());
    }
}

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> OnPress
    for Action<S, M, FrameInstant>
{
    #[inline]
    fn press(&self, lease: &mut Lease<'_>, at: FrameInstant) {
        lease.fire(self, at);
    }
}

/// Handle to an [`ActionBayState`]: top-level [`StateId<ActionBayState>`], embedded
/// [`Lens<S, ActionBayState>`], or indexed [`LensAtMut<S, ActionBayState>`].
/// Sealed.
pub trait ActionBayStore: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Read pad `index`'s committed [`PadSlot`] in `Paint`.
    #[doc(hidden)]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, index: usize) -> PadSlot;

    /// Queue a `Place`-lane update of pad slots `0..count` via [`PlaceCx::update`],
    /// marking `Paint` only on pads whose [`PadSlot`] changed.
    #[doc(hidden)]
    fn write_slots(self, cx: &mut PlaceCx<'_>, slots: [PadSlot; MAX_ACTION_PADS], count: usize);
}

impl sealed::Sealed for StateId<ActionBayState> {}
impl ActionBayStore for StateId<ActionBayState> {
    #[inline]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, index: usize) -> PadSlot {
        *rd.local(&rd.state(self).slots[index])
    }

    #[inline]
    fn write_slots(self, cx: &mut PlaceCx<'_>, slots: [PadSlot; MAX_ACTION_PADS], count: usize) {
        cx.update(self, move |st, marks| {
            for (dst, &src) in st.slots.iter_mut().zip(slots.iter()).take(count) {
                dst.set(marks, src);
            }
        });
    }
}

impl<S: CoreState> ActionBayStore for Lens<S, ActionBayState> {
    #[inline]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, index: usize) -> PadSlot {
        *rd.local(&rd.field(self).slots[index])
    }

    #[inline]
    fn write_slots(self, cx: &mut PlaceCx<'_>, slots: [PadSlot; MAX_ACTION_PADS], count: usize) {
        cx.update(self.state(), move |s, marks| {
            let st = self.get_mut(s);
            for (dst, &src) in st.slots.iter_mut().zip(slots.iter()).take(count) {
                dst.set(marks, src);
            }
        });
    }
}

impl<S, C> sealed::Sealed for LensAtMut<S, C> {}
impl<S: CoreState> ActionBayStore for LensAtMut<S, ActionBayState> {
    #[inline]
    fn read_slot(self, rd: &Rd<'_, lane::Paint>, index: usize) -> PadSlot {
        *rd.local(&rd.field_at(self.read()).slots[index])
    }

    #[inline]
    fn write_slots(self, cx: &mut PlaceCx<'_>, slots: [PadSlot; MAX_ACTION_PADS], count: usize) {
        cx.update(self.state(), move |s, marks| {
            let st = self.get_mut(s);
            for (dst, &src) in st.slots.iter_mut().zip(slots.iter()).take(count) {
                dst.set(marks, src);
            }
        });
    }
}

/// Optional list of line-2 [`Hint`] keycaps carried by [`super::ActionPad`].
/// Sealed.
pub trait PadHints: sealed::Sealed + Clone + PartialEq + Send + 'static {
    /// Hint label source type.
    #[doc(hidden)]
    type Source: LabelSource + Clone;
    /// Hint disabled source type.
    #[doc(hidden)]
    type Dis: BoolSource;

    /// Whether these hints appear only while the pad is staged (`true`) or
    /// always on line 2 (`false`).
    #[doc(hidden)]
    fn staged_only(&self) -> bool;

    /// Number of hints in this list.
    #[doc(hidden)]
    fn len(&self) -> usize;

    /// Whether this hint list is empty.
    #[doc(hidden)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Hint at `index`, if present.
    #[doc(hidden)]
    fn get(&self, index: usize) -> Option<&Hint<Self::Source, Self::Dis>>;
}

impl PadHints for () {
    type Source = crate::text::Text;
    type Dis = bool;

    #[inline]
    fn staged_only(&self) -> bool {
        false
    }

    #[inline]
    fn len(&self) -> usize {
        0
    }

    #[inline]
    fn get(&self, _index: usize) -> Option<&Hint<Self::Source, Self::Dis>> {
        None
    }
}

/// Stored line-2 keycap hints on an [`super::ActionPad`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintRow<Source, Dis> {
    pub(crate) list: InlineList<Hint<Source, Dis>>,
    pub(crate) staged_only: bool,
}

impl<Source, Dis> sealed::Sealed for HintRow<Source, Dis> {}
impl<Source: LabelSource + Clone, Dis: BoolSource> PadHints for HintRow<Source, Dis> {
    type Source = Source;
    type Dis = Dis;

    #[inline]
    fn staged_only(&self) -> bool {
        self.staged_only
    }

    #[inline]
    fn len(&self) -> usize {
        self.list.len()
    }

    #[inline]
    fn get(&self, index: usize) -> Option<&Hint<Source, Dis>> {
        self.list.get(index)
    }
}
