//! Sealed reactive source and row-list traits for [`super::Readout`] and
//! [`super::ReadoutRow`].
//!
//! Every dynamic cell (finish, blocker, head, row caption/figure/change, tone,
//! refusal) is read strictly in `Paint` (`0` Build, `0` Measure, `0` Place)
//! and accepts `Local` and `Shared` cells through [`Lens`] and [`LensAt`].

use kui_core::cells::{Local, Shared};
use kui_core::layout::Align2;
use kui_core::phase::{Lens, LensAt, PaintCx, Rd, State, lane};
use kui_records::Paint;
use kui_text::StyleId;

use crate::chip::ToneSource;
use crate::feel::Finish;
use crate::label::{DEFAULT_DYNAMIC_RESERVE, LabelSlot, LabelSource};
use crate::text::{InlineText, Text};
use crate::theme::Tone;
use crate::ui::Ui;

mod sealed {
    pub trait Sealed {}
}

/// A cell holding a [`Finish`] or [`Tone`] (`Local` or `Shared`), read in
/// `Paint` only. Sealed.
pub trait FinishCell: sealed::Sealed + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_finish_cell(&self, rd: &Rd<'_, lane::Paint>) -> Finish;
}

impl sealed::Sealed for Local<Finish> {}
impl FinishCell for Local<Finish> {
    #[inline]
    fn read_finish_cell(&self, rd: &Rd<'_, lane::Paint>) -> Finish {
        *rd.local(self)
    }
}

impl sealed::Sealed for Shared<Finish> {}
impl FinishCell for Shared<Finish> {
    #[inline]
    fn read_finish_cell(&self, rd: &Rd<'_, lane::Paint>) -> Finish {
        *rd.shared(self)
    }
}

impl sealed::Sealed for Local<Tone> {}
impl FinishCell for Local<Tone> {
    #[inline]
    fn read_finish_cell(&self, rd: &Rd<'_, lane::Paint>) -> Finish {
        rd.local(self).finish()
    }
}

impl sealed::Sealed for Shared<Tone> {}
impl FinishCell for Shared<Tone> {
    #[inline]
    fn read_finish_cell(&self, rd: &Rd<'_, lane::Paint>) -> Finish {
        rd.shared(self).finish()
    }
}

/// A source for [`super::Readout`]'s finish: static [`Finish`], [`Tone`], or a
/// [`Lens`] / [`LensAt`] over `Local`/`Shared` of [`Finish`] or [`Tone`], read
/// in `Paint` only. Sealed.
pub trait FinishSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_finish(self, rd: &Rd<'_, lane::Paint>) -> Finish;
}

impl sealed::Sealed for Finish {}
impl FinishSource for Finish {
    #[inline]
    fn read_finish(self, _rd: &Rd<'_, lane::Paint>) -> Finish {
        self
    }
}

impl sealed::Sealed for Tone {}
impl FinishSource for Tone {
    #[inline]
    fn read_finish(self, _rd: &Rd<'_, lane::Paint>) -> Finish {
        self.finish()
    }
}

impl<S, C> sealed::Sealed for Lens<S, C> {}
impl<S: State, C: FinishCell> FinishSource for Lens<S, C> {
    #[inline]
    fn read_finish(self, rd: &Rd<'_, lane::Paint>) -> Finish {
        rd.field(self).read_finish_cell(rd)
    }
}

impl<S, C> sealed::Sealed for LensAt<S, C> {}
impl<S: State, C: FinishCell> FinishSource for LensAt<S, C> {
    #[inline]
    fn read_finish(self, rd: &Rd<'_, lane::Paint>) -> Finish {
        rd.field_at(self).read_finish_cell(rd)
    }
}

/// A text value representing an optional row-1 blocker: empty / `None` means
/// inactive; any non-empty string activates the blocker on row 1. Sealed.
pub trait BlockerValue: sealed::Sealed + 'static {
    /// Default glyph reserve for this blocker value type.
    #[doc(hidden)]
    const DEFAULT_RESERVE: u32 = DEFAULT_DYNAMIC_RESERVE;

    /// Active blocker text, or `None` when no blocker is present.
    #[doc(hidden)]
    fn as_blocker_str(&self) -> Option<&str>;
}

impl sealed::Sealed for Text {}
impl BlockerValue for Text {
    #[inline]
    fn as_blocker_str(&self) -> Option<&str> {
        let s = self.as_str();
        (!s.is_empty()).then_some(s)
    }
}

impl sealed::Sealed for String {}
impl BlockerValue for String {
    #[inline]
    fn as_blocker_str(&self) -> Option<&str> {
        (!self.is_empty()).then_some(self.as_str())
    }
}

impl sealed::Sealed for &'static str {}
impl BlockerValue for &'static str {
    #[inline]
    fn as_blocker_str(&self) -> Option<&str> {
        (!self.is_empty()).then_some(*self)
    }
}

impl<const N: usize> sealed::Sealed for InlineText<N> {}
impl<const N: usize> BlockerValue for InlineText<N> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "inline text capacity fits u32"
    )]
    const DEFAULT_RESERVE: u32 = N as u32;

    #[inline]
    fn as_blocker_str(&self) -> Option<&str> {
        let s = self.as_str();
        (!s.is_empty()).then_some(s)
    }
}

impl<T: BlockerValue> sealed::Sealed for Option<T> {}
impl<T: BlockerValue> BlockerValue for Option<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;

    #[inline]
    fn as_blocker_str(&self) -> Option<&str> {
        self.as_ref().and_then(BlockerValue::as_blocker_str)
    }
}

/// A cell holding a [`BlockerValue`] (`Local` or `Shared`), read in `Paint`
/// only. Sealed.
pub trait BlockerCell: sealed::Sealed + 'static {
    /// Default glyph reserve for this cell's blocker value.
    #[doc(hidden)]
    const DEFAULT_RESERVE: u32;

    /// Read in `Paint` and inspect the active blocker string, if any.
    #[doc(hidden)]
    fn with_blocker<R>(&self, rd: &Rd<'_, lane::Paint>, f: impl FnOnce(Option<&str>) -> R) -> R;
}

impl<T: BlockerValue> sealed::Sealed for Local<T> {}
impl<T: BlockerValue> BlockerCell for Local<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;

    #[inline]
    fn with_blocker<R>(&self, rd: &Rd<'_, lane::Paint>, f: impl FnOnce(Option<&str>) -> R) -> R {
        f(rd.local(self).as_blocker_str())
    }
}

impl<T: BlockerValue + Send + Sync> sealed::Sealed for Shared<T> {}
impl<T: BlockerValue + Send + Sync> BlockerCell for Shared<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;

    #[inline]
    fn with_blocker<R>(&self, rd: &Rd<'_, lane::Paint>, f: impl FnOnce(Option<&str>) -> R) -> R {
        f(rd.shared(self).as_blocker_str())
    }
}

/// A source for [`super::Readout`]'s row-1 blocker, read strictly in `Paint`.
///
/// Accepts `()` (none), static [`Text`] / `&'static str` / `Option<...>`, or a
/// [`Lens`] / [`LensAt`] over `Local`/`Shared` of any [`BlockerValue`]. Sealed.
pub trait BlockerSource: sealed::Sealed + Clone + PartialEq + Send + 'static {
    /// Whether this source can ever produce an active blocker.
    #[doc(hidden)]
    const HAS_BLOCKER: bool;

    /// Suggested glyph reserve for the blocker text.
    #[doc(hidden)]
    fn reserve_glyphs(&self) -> u32;

    /// Tracked Paint check: `true` iff a non-empty blocker is active.
    #[doc(hidden)]
    fn is_active(&self, rd: &Rd<'_, lane::Paint>) -> bool;

    /// Tracked Paint read: if active, paints the blocker at `at` in `style`
    /// (bounded to `max_width`) with `paint` and returns `true`; otherwise
    /// returns `false`.
    #[doc(hidden)]
    fn paint_blocker(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        max_width: f32,
        paint: Paint,
    ) -> bool;
}

impl sealed::Sealed for () {}
impl BlockerSource for () {
    const HAS_BLOCKER: bool = false;

    #[inline]
    fn reserve_glyphs(&self) -> u32 {
        0
    }

    #[inline]
    fn is_active(&self, _rd: &Rd<'_, lane::Paint>) -> bool {
        false
    }

    #[inline]
    fn paint_blocker(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        _cx: &mut PaintCx<'_>,
        _at: [f32; 2],
        _style: StyleId,
        _max_width: f32,
        _paint: Paint,
    ) -> bool {
        false
    }
}

#[inline]
fn paint_opt_blocker(
    text: Option<&str>,
    cx: &mut PaintCx<'_>,
    at: [f32; 2],
    style: StyleId,
    max_width: f32,
    paint: Paint,
) -> bool {
    let Some(text) = text else {
        return false;
    };
    if paint != Paint::CLEAR {
        cx.text_str_within(at, text, style, max_width, Align2::LEFT_CENTER, paint);
    }
    true
}

impl BlockerSource for Text {
    const HAS_BLOCKER: bool = true;

    #[inline]
    fn reserve_glyphs(&self) -> u32 {
        u32::try_from(self.len()).unwrap_or(u32::MAX)
    }

    #[inline]
    fn is_active(&self, _rd: &Rd<'_, lane::Paint>) -> bool {
        self.as_blocker_str().is_some()
    }

    #[inline]
    fn paint_blocker(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        max_width: f32,
        paint: Paint,
    ) -> bool {
        paint_opt_blocker(self.as_blocker_str(), cx, at, style, max_width, paint)
    }
}

impl BlockerSource for &'static str {
    const HAS_BLOCKER: bool = true;

    #[inline]
    fn reserve_glyphs(&self) -> u32 {
        u32::try_from(self.len()).unwrap_or(u32::MAX)
    }

    #[inline]
    fn is_active(&self, _rd: &Rd<'_, lane::Paint>) -> bool {
        self.as_blocker_str().is_some()
    }

    #[inline]
    fn paint_blocker(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        max_width: f32,
        paint: Paint,
    ) -> bool {
        paint_opt_blocker(self.as_blocker_str(), cx, at, style, max_width, paint)
    }
}

impl BlockerSource for Option<Text> {
    const HAS_BLOCKER: bool = true;

    #[inline]
    fn reserve_glyphs(&self) -> u32 {
        self.as_ref()
            .map_or(0, |t| u32::try_from(t.len()).unwrap_or(u32::MAX))
    }

    #[inline]
    fn is_active(&self, _rd: &Rd<'_, lane::Paint>) -> bool {
        self.as_blocker_str().is_some()
    }

    #[inline]
    fn paint_blocker(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        max_width: f32,
        paint: Paint,
    ) -> bool {
        paint_opt_blocker(self.as_blocker_str(), cx, at, style, max_width, paint)
    }
}

impl BlockerSource for Option<&'static str> {
    const HAS_BLOCKER: bool = true;

    #[inline]
    fn reserve_glyphs(&self) -> u32 {
        self.map_or(0, |s| u32::try_from(s.len()).unwrap_or(u32::MAX))
    }

    #[inline]
    fn is_active(&self, _rd: &Rd<'_, lane::Paint>) -> bool {
        self.as_blocker_str().is_some()
    }

    #[inline]
    fn paint_blocker(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        max_width: f32,
        paint: Paint,
    ) -> bool {
        paint_opt_blocker(self.as_blocker_str(), cx, at, style, max_width, paint)
    }
}

impl<S: State, C: BlockerCell> BlockerSource for Lens<S, C> {
    const HAS_BLOCKER: bool = true;

    #[inline]
    fn reserve_glyphs(&self) -> u32 {
        C::DEFAULT_RESERVE
    }

    #[inline]
    fn is_active(&self, rd: &Rd<'_, lane::Paint>) -> bool {
        rd.field(*self).with_blocker(rd, |s| s.is_some())
    }

    #[inline]
    fn paint_blocker(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        max_width: f32,
        paint: Paint,
    ) -> bool {
        rd.field(*self).with_blocker(rd, |s| {
            paint_opt_blocker(s, cx, at, style, max_width, paint)
        })
    }
}

impl<S: State, C: BlockerCell> BlockerSource for LensAt<S, C> {
    const HAS_BLOCKER: bool = true;

    #[inline]
    fn reserve_glyphs(&self) -> u32 {
        C::DEFAULT_RESERVE
    }

    #[inline]
    fn is_active(&self, rd: &Rd<'_, lane::Paint>) -> bool {
        rd.field_at(*self).with_blocker(rd, |s| s.is_some())
    }

    #[inline]
    fn paint_blocker(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        max_width: f32,
        paint: Paint,
    ) -> bool {
        rd.field_at(*self).with_blocker(rd, |s| {
            paint_opt_blocker(s, cx, at, style, max_width, paint)
        })
    }
}

/// Optional text slot inside a [`super::ReadoutRow`] (`()` for absent, or
/// [`RowText<Src>`] carrying a [`LabelSource`]). Never read in `Measure`.
/// Sealed.
pub trait RowTextSpec: sealed::Sealed + Clone + PartialEq + Send + 'static {
    /// Whether this slot carries text.
    #[doc(hidden)]
    const PRESENT: bool;

    /// Default glyph reserve for this slot.
    #[doc(hidden)]
    fn default_reserve(&self) -> u32;

    /// Paint this slot in `Paint`.
    #[doc(hidden)]
    #[expect(
        clippy::too_many_arguments,
        reason = "paint verb coordinates, style, alignment, paint, and slot"
    )]
    fn paint_row_text(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    );
}

impl RowTextSpec for () {
    const PRESENT: bool = false;

    #[inline]
    fn default_reserve(&self) -> u32 {
        0
    }

    #[inline]
    fn paint_row_text(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        _cx: &mut PaintCx<'_>,
        _at: [f32; 2],
        _style: StyleId,
        _align: Align2,
        _paint: Paint,
        _slot: LabelSlot,
    ) {
    }
}

/// Present text slot inside a [`super::ReadoutRow`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowText<Src> {
    pub(crate) source: Src,
    pub(crate) default_reserve: u32,
}

impl<Src> sealed::Sealed for RowText<Src> {}
impl<Src: LabelSource + Clone> RowTextSpec for RowText<Src> {
    const PRESENT: bool = true;

    #[inline]
    fn default_reserve(&self) -> u32 {
        self.default_reserve
    }

    #[inline]
    fn paint_row_text(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        self.source
            .paint_source(rd, cx, at, style, align, paint, slot);
    }
}

/// Optional head line specification on [`super::Readout`]. Sealed.
pub trait ReadoutHeadSpec: sealed::Sealed + Clone + PartialEq + Send + 'static {
    /// Whether this readout mounts a head-line child node.
    #[doc(hidden)]
    const HAS_HEAD: bool;

    /// Mount the head node under `ui` when present.
    #[doc(hidden)]
    fn build_head(&self, ui: &mut Ui<'_>);
}

impl ReadoutHeadSpec for () {
    const HAS_HEAD: bool = false;

    #[inline]
    fn build_head(&self, _ui: &mut Ui<'_>) {}
}

/// Configured head line for [`super::Readout`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadSpec<Src, T> {
    pub(crate) source: Src,
    pub(crate) style: StyleId,
    pub(crate) tone: T,
    pub(crate) reserve_glyphs: u32,
}

impl<Src, T> sealed::Sealed for HeadSpec<Src, T> {}
impl<Src: LabelSource + Clone, T: ToneSource> ReadoutHeadSpec for HeadSpec<Src, T> {
    const HAS_HEAD: bool = true;

    fn build_head(&self, ui: &mut Ui<'_>) {
        ui.key(0x52_44_48_44_u64)
            .add(super::ReadoutHeadNode { head: self.clone() });
    }
}

/// Type-level list of rows held by [`super::Readout`] (zero heap allocations
/// on `Build`). Sealed.
pub trait RowList: sealed::Sealed + Clone + PartialEq + Send + 'static {
    /// Number of explicitly added rows in this list.
    #[doc(hidden)]
    const LEN: usize;

    /// Mount every row child in order (`0..LEN`), binding `blocker` /
    /// `blocker_tone` onto row `0` (row 1 in user terms).
    #[doc(hidden)]
    fn build_rows<Blk: BlockerSource, BlkT: ToneSource>(
        &self,
        ui: &mut Ui<'_>,
        default_style: StyleId,
        blocker: &Blk,
        blocker_tone: BlkT,
        blocker_reserve: u32,
        next_index: usize,
    );
}

impl RowList for () {
    const LEN: usize = 0;

    #[inline]
    fn build_rows<Blk: BlockerSource, BlkT: ToneSource>(
        &self,
        _ui: &mut Ui<'_>,
        _default_style: StyleId,
        _blocker: &Blk,
        _blocker_tone: BlkT,
        _blocker_reserve: u32,
        _next_index: usize,
    ) {
    }
}

/// One row appended to a [`RowList`] inside [`super::Readout`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub struct RowCons<Prev, Row> {
    pub(crate) prev: Prev,
    pub(crate) row: Row,
}

impl<Prev, Row> sealed::Sealed for RowCons<Prev, Row> {}
impl<Prev: RowList, Row: super::RowMount> RowList for RowCons<Prev, Row> {
    const LEN: usize = Prev::LEN + 1;

    fn build_rows<Blk: BlockerSource, BlkT: ToneSource>(
        &self,
        ui: &mut Ui<'_>,
        default_style: StyleId,
        blocker: &Blk,
        blocker_tone: BlkT,
        blocker_reserve: u32,
        next_index: usize,
    ) {
        self.prev.build_rows(
            ui,
            default_style,
            blocker,
            blocker_tone,
            blocker_reserve,
            next_index,
        );
        let slot = next_index + Prev::LEN;
        if slot < super::MAX_READOUT_ROWS {
            if slot == 0 {
                self.row.mount_row(
                    ui,
                    slot,
                    default_style,
                    blocker.clone(),
                    blocker_tone,
                    blocker_reserve,
                );
            } else {
                self.row
                    .mount_row(ui, slot, default_style, (), Tone::Negative, 0);
            }
        }
    }
}
