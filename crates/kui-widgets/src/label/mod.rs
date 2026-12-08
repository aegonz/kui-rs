//! [`Label`]: a themed text leaf widget with prop, cell, and memo sources.
//!
//! A [`Label`] draws one text string in a declared [`StyleId`], tinted by a
//! theme [`Token`] (default [`Token::Text`], never a literal colour) and
//! aligned inside its box by [`Align2`] (default [`Align2::LEFT_TOP`]).
//!
//! Three constructors match the three lifetimes of text in KUI:
//! - [`Label::text`]: prop-bound `'static` or pointer-shared [`Text`].
//! - [`Label::of`]: reads a state cell ([`Local`], [`Latest`], [`Shared`] or
//!   [`Memo`]) directly in Measure and Paint through the field's [`Lens`]
//!   (`state!` makes one per field) or one element's [`LensAt`], so a ticking
//!   value re-runs only that label's Measure and Paint (`0` Builds on the
//!   enclosing component).
//! - [`Label::memo`]: reads a [`Memo<T>`] directly in Measure and Paint; when
//!   paired with [`InlineText`], sub-precision ticks backdate in the memo and
//!   run `0` Build, `0` Measure, and `0` Paint.
//!
//! **A live figure reads in Paint only.** [`Label::fixed_chars`] reserves a
//! slot of `n` figures at mount ([`Label::fixed_like`]: a template's width),
//! so Measure reads nothing of the source and a
//! tick re-runs Paint alone (`0` Build, `0` Measure, `0` Place). KUI's own
//! values (its integers, floats, [`Fixed`], [`Num`], [`NumBuf`] and texts)
//! never ellipsize in a slot: one that fits draws unbounded, whole even in a
//! parent narrower than the slot, and one too long for its slot (or, placed
//! from the numeric table, too wide) draws the overflow mark `####` in
//! [`Token::Warning`] ink, unbounded too, in a slot at least as wide as the
//! mark. Measure shapes the mark at mount, so the frame that first shows it
//! finds the shape cached unless the shape cache has evicted it since (that
//! draw then shapes it once). An app's own [`LabelValue`] draws in a slot as
//! its [`LabelValue::paint_in_slot`] says ([`LabelSlot::paint_text`] draws
//! a text as KUI's own values do).
//!
//! `Label` requires an installed theme (`Look::scope()`), subscribes to no
//! feel cells (feel switches skip it), and resolves ink through the palette
//! (scheme and palette switches update it with `0` lane runs).

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use kui_core::cells::{ByPtr, Latest, Local, Shared, Words};
use kui_core::layout::{Align, Align2, Size};
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::numeric::{Fixed, MAX_NUM_BYTES, Num, NumBuf};
use kui_core::phase::{Body, Lens, LensAt, MeasureCx, Memo, PaintCx, Rd, State, TextSize, lane};
use kui_records::Paint;
use kui_text::StyleId;

use crate::kinds;
use crate::look::WidgetProps;
use crate::text::{InlineText, Text};
use crate::theme::Token;
use crate::widget::Widget;

mod sealed {
    pub trait Sealed {}
}

/// Default glyph reserve for dynamic cell/memo text whose maximum byte length
/// is not statically known (e.g. `Local<String>`).
///
/// Callers showing longer strings pass [`Label::reserve`] so steady updates
/// never exceed reserve.
pub const DEFAULT_DYNAMIC_RESERVE: u32 = 64;

/// Default glyph reserve for unformatted `f32`/`f64` [`LabelValue`]s: covers
/// values up to roughly `1e31` (or `1e15` with fractional digits). Rust's
/// `Display` for floats never uses scientific notation, so values outside that
/// range should pass [`Label::reserve`] or format into [`InlineText`]/[`Num`].
const DEFAULT_FLOAT_RESERVE: u32 = 32;

/// The overflow mark, cut to a slot narrower than four figures.
const MARK: &str = "####";

/// A [`Label::fixed_chars`] slot, as Paint draws a value into it: how many
/// characters fit, how wide a value may be, and the ink of the overflow mark
/// drawn instead of a value that does not fit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabelSlot {
    /// The characters that fit; `0` is no slot.
    pub chars: u8,
    /// The overflow mark's ink ([`Token::Warning`]).
    pub mark: Paint,
    /// The slot's room in points, the width a value the numeric table
    /// places fits in ([`PaintCx::text_str_in_slot`]): the widest of the
    /// label's box, its template (or `chars` zeros) and its mark, as its
    /// Measure placed them.
    pub room: f32,
}

impl LabelSlot {
    /// No slot: a value draws whole.
    pub const NONE: Self = Self {
        chars: 0,
        mark: Paint::CLEAR,
        room: 0.0,
    };

    /// Whether a value of `chars` characters fits: always with no slot.
    ///
    /// A character is a Unicode scalar value (a `char`), not what a reader
    /// sees as one: a text with a combining mark counts the mark, so it may
    /// draw the overflow mark though its letters would fit. A value that
    /// fits by count must also fit by width when the numeric table places it
    /// (within [`Self::room`]: a `%` is wider than a figure); a
    /// shaped one fits by count alone, so a fitting text with a character
    /// wider than a figure (`—`, a wide letter) draws past the slot by the
    /// difference, whole.
    #[must_use]
    pub const fn fits(self, chars: usize) -> bool {
        self.chars == 0 || chars <= self.chars as usize
    }

    /// The mark this slot draws: `####`, cut to a narrower slot.
    #[must_use]
    pub const fn mark_text(self) -> &'static str {
        mark_text(self.chars)
    }

    /// Draw the overflow mark anchored at `at` in `style`, aligned by
    /// `align`: unbounded ([`PaintCx::text_str_unbounded`]), so a parent
    /// narrower than the mark never ellipsizes it, and every label of a
    /// style shares one shape in the shape cache, the one its Measure made
    /// (`#` is outside the numeric face's table, so it is shaped, never
    /// placed from the table).
    pub fn paint_mark(self, cx: &mut PaintCx<'_>, at: [f32; 2], style: StyleId, align: Align2) {
        cx.text_str_unbounded(at, self.mark_text(), style, align, self.mark);
    }

    /// Draw `text` anchored at `at` in `style`, aligned by `align`, tinted
    /// with `paint`, as KUI's own values draw in a slot: when it fits by
    /// count ([`Self::fits`]) and, placed from the numeric table, by width
    /// (within [`Self::room`], [`PaintCx::text_str_in_slot`]), unbounded (a
    /// number never ellipsizes, and the slot holds its room), else the
    /// overflow mark ([`Self::paint_mark`]). With no slot it draws unbounded,
    /// whatever its length. An app's own [`LabelValue::paint_in_slot`] is
    /// this one call, with the value's text.
    pub fn paint_text(
        self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        text: &str,
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        self.paint_counted(cx, at, text, text.chars().count(), style, align, paint);
    }

    /// Draw `text`, of `chars` characters, when it fits by count and, placed
    /// from the numeric table, by width ([`PaintCx::text_str_in_slot`]),
    /// else the mark. With no slot it draws unbounded, whatever its length.
    #[expect(
        clippy::too_many_arguments,
        reason = "a paint verb's arguments, and the count"
    )]
    fn paint_counted(
        self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        text: &str,
        chars: usize,
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        if self.chars == 0 {
            cx.text_str_unbounded(at, text, style, align, paint);
        } else if !(self.fits(chars)
            && cx.text_str_in_slot(at, text, style, self.room, align, paint))
        {
            self.paint_mark(cx, at, style, align);
        }
    }

    /// Draw `args` when its text fits, else the mark: written into a stack
    /// buffer first, so the check allocates nothing.
    fn paint_args(
        self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        args: fmt::Arguments<'_>,
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        let mut text = SlotText {
            bytes: [0; SLOT_TEXT_BYTES],
            len: 0,
            full: false,
        };
        fmt::Write::write_fmt(&mut text, args).expect("a Display implementation returned an error");
        match text.as_str() {
            Some(text) => self.paint_text(cx, at, text, style, align, paint),
            None => self.paint_mark(cx, at, style, align),
        }
    }
}

/// `####` cut to `chars` characters.
const fn mark_text(chars: u8) -> &'static str {
    match chars {
        1 => "#",
        2 => "##",
        3 => "###",
        _ => MARK,
    }
}

/// [`mark_text`] as a [`Num`], for Measure's unbounded verb
/// ([`MeasureCx::numeric`]), which shapes the shape Paint's
/// [`LabelSlot::paint_mark`] draws.
pub(crate) fn mark_num(chars: u8) -> Num {
    let mark = NumBuf::from_ascii(mark_text(chars).as_bytes()).expect("ASCII within MAX_NUM_BYTES");
    Num::from_buf(mark)
}

/// Bytes enough for any value a slot of [`MAX_NUM_BYTES`] characters holds,
/// four bytes a character: a text that passes them overflows any slot.
const SLOT_TEXT_BYTES: usize = 4 * MAX_NUM_BYTES;

/// A `Display` written for a slot check: whole characters only, and full
/// once one does not fit.
struct SlotText {
    bytes: [u8; SLOT_TEXT_BYTES],
    len: usize,
    full: bool,
}

impl SlotText {
    /// The text, unless it passed the buffer.
    fn as_str(&self) -> Option<&str> {
        if self.full {
            return None;
        }
        std::str::from_utf8(&self.bytes[..self.len]).ok()
    }
}

impl fmt::Write for SlotText {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        if self.full || end > SLOT_TEXT_BYTES {
            self.full = true;
        } else {
            self.bytes[self.len..end].copy_from_slice(s.as_bytes());
            self.len = end;
        }
        Ok(())
    }
}

/// A value that [`Label::of`] or [`Label::memo`] can measure and paint in
/// Measure and Paint with zero steady-frame heap allocations.
pub trait LabelValue: 'static {
    /// Default glyph reserve when [`Label::reserve`] is not explicitly set.
    const DEFAULT_RESERVE: u32 = DEFAULT_DYNAMIC_RESERVE;

    /// Measure `self` in `style`.
    fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize;

    /// Paint `self` anchored at `at` in `style`, aligned by `align`, tinted
    /// with `paint`.
    fn paint_value(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    );

    /// Paint `self` into a [`Label::fixed_chars`] slot: unbounded when its
    /// text fits ([`PaintCx::text_str_in_slot`], so an ellipsizing style
    /// never cuts it), else the slot's overflow mark
    /// ([`LabelSlot::paint_mark`]). KUI's values check; the default draws as
    /// [`Self::paint_value`] does, for a type that cannot tell its length.
    /// A value that can write its text checks in one call:
    /// [`LabelSlot::paint_text`].
    ///
    /// A newtype that wraps a KUI value must delegate this method as well
    /// as the other two: with the default, it draws bounded, as its
    /// `paint_value` does, so an ellipsizing style can cut its figures and
    /// it never draws the mark.
    fn paint_in_slot(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        let _ = slot;
        self.paint_value(cx, at, style, align, paint);
    }
}

/// Paint `value`, in `slot` when it has one.
pub(crate) fn paint_value_in<T: LabelValue + ?Sized>(
    value: &T,
    cx: &mut PaintCx<'_>,
    at: [f32; 2],
    style: StyleId,
    align: Align2,
    paint: Paint,
    slot: LabelSlot,
) {
    if slot.chars == 0 {
        value.paint_value(cx, at, style, align, paint);
    } else {
        value.paint_in_slot(cx, at, style, align, paint, slot);
    }
}

macro_rules! impl_str_label_value {
    ($($ty:ty => |$v:ident| $as_str:expr;)*) => {$(
        impl LabelValue for $ty {
            fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
                let $v = self;
                cx.text($as_str, style)
            }

            fn paint_value(
                &self,
                cx: &mut PaintCx<'_>,
                at: [f32; 2],
                style: StyleId,
                align: Align2,
                paint: Paint,
            ) {
                let $v = self;
                cx.text_str(at, $as_str, style, align, paint);
            }

            fn paint_in_slot(
                &self,
                cx: &mut PaintCx<'_>,
                at: [f32; 2],
                style: StyleId,
                align: Align2,
                paint: Paint,
                slot: LabelSlot,
            ) {
                let $v = self;
                slot.paint_text(cx, at, $as_str, style, align, paint);
            }
        }
    )*};
}

impl_str_label_value! {
    &'static str => |s| s;
    String => |s| s.as_str();
    Box<str> => |s| s;
    Arc<str> => |s| s;
    ByPtr<Arc<str>> => |s| s;
    Text => |s| s.as_str();
}

impl<const N: usize> LabelValue for InlineText<N> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped at u32::MAX so the const fits u32 on every target"
    )]
    const DEFAULT_RESERVE: u32 = if N > u32::MAX as usize {
        u32::MAX
    } else {
        N as u32
    };

    fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
        cx.text(self.as_str(), style)
    }

    fn paint_value(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        cx.text_str(at, self.as_str(), style, align, paint);
    }

    fn paint_in_slot(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        slot.paint_text(cx, at, self.as_str(), style, align, paint);
    }
}

impl LabelValue for Num {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "MAX_NUM_BYTES is 48, well within u32"
    )]
    const DEFAULT_RESERVE: u32 = MAX_NUM_BYTES as u32;

    fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
        let buf = self.format();
        cx.text(buf.as_str(), style)
    }

    fn paint_value(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        let buf = self.format();
        cx.text_str(at, buf.as_str(), style, align, paint);
    }

    fn paint_in_slot(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        self.format()
            .paint_in_slot(cx, at, style, align, paint, slot);
    }
}

impl LabelValue for NumBuf {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "MAX_NUM_BYTES is 48, well within u32"
    )]
    const DEFAULT_RESERVE: u32 = MAX_NUM_BYTES as u32;

    fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
        cx.text(self.as_str(), style)
    }

    fn paint_value(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        cx.text_str(at, self.as_str(), style, align, paint);
    }

    fn paint_in_slot(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        // ASCII: one byte a character. A fitting value draws unbounded, as
        // the mark does: an ellipsizing style never cuts its figures.
        slot.paint_counted(cx, at, self.as_str(), self.len(), style, align, paint);
    }
}

/// An exact decimal, written by [`Num::scaled`]: its own digits, no `f64`.
impl LabelValue for Fixed {
    /// A sign and nineteen digits, or `0.` and eighteen decimals.
    const DEFAULT_RESERVE: u32 = 21;

    fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
        Num::scaled(*self).measure_value(cx, style)
    }

    fn paint_value(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        Num::scaled(*self).paint_value(cx, at, style, align, paint);
    }

    fn paint_in_slot(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        Num::scaled(*self).paint_in_slot(cx, at, style, align, paint, slot);
    }
}

macro_rules! impl_num_int_label_value {
    ($($ty:ty : $reserve:expr => |$v:ident| $to_num:expr;)*) => {$(
        impl LabelValue for $ty {
            const DEFAULT_RESERVE: u32 = $reserve;

            fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
                let $v = *self;
                if let Some(num) = $to_num {
                    let buf = num.format();
                    return cx.text(buf.as_str(), style);
                }
                cx.text_args(format_args!("{self}"), style)
            }

            fn paint_value(
                &self,
                cx: &mut PaintCx<'_>,
                at: [f32; 2],
                style: StyleId,
                align: Align2,
                paint: Paint,
            ) {
                let $v = *self;
                if let Some(num) = $to_num {
                    let buf = num.format();
                    cx.text_str(at, buf.as_str(), style, align, paint);
                    return;
                }
                cx.text(at, format_args!("{self}"), style, align, paint);
            }

            fn paint_in_slot(
                &self,
                cx: &mut PaintCx<'_>,
                at: [f32; 2],
                style: StyleId,
                align: Align2,
                paint: Paint,
                slot: LabelSlot,
            ) {
                let $v = *self;
                if let Some(num) = $to_num {
                    num.format().paint_in_slot(cx, at, style, align, paint, slot);
                    return;
                }
                slot.paint_args(cx, at, format_args!("{self}"), style, align, paint);
            }
        }
    )*};
}

impl_num_int_label_value! {
    u8: 3 => |v| Some(Num::uint(u64::from(v)));
    u16: 5 => |v| Some(Num::uint(u64::from(v)));
    u32: 10 => |v| Some(Num::uint(u64::from(v)));
    u64: 20 => |v| Some(Num::uint(v));
    usize: 20 => |v| u64::try_from(v).ok().map(Num::uint);
    i8: 4 => |v| Some(Num::int(i64::from(v)));
    i16: 6 => |v| Some(Num::int(i64::from(v)));
    i32: 11 => |v| Some(Num::int(i64::from(v)));
    i64: 20 => |v| Some(Num::int(v));
    isize: 20 => |v| i64::try_from(v).ok().map(Num::int);
}

macro_rules! impl_display_label_value {
    ($($ty:ty : $reserve:expr;)*) => {$(
        impl LabelValue for $ty {
            const DEFAULT_RESERVE: u32 = $reserve;

            fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
                cx.text_args(format_args!("{self}"), style)
            }

            fn paint_value(
                &self,
                cx: &mut PaintCx<'_>,
                at: [f32; 2],
                style: StyleId,
                align: Align2,
                paint: Paint,
            ) {
                cx.text(at, format_args!("{self}"), style, align, paint);
            }

            fn paint_in_slot(
                &self,
                cx: &mut PaintCx<'_>,
                at: [f32; 2],
                style: StyleId,
                align: Align2,
                paint: Paint,
                slot: LabelSlot,
            ) {
                slot.paint_args(cx, at, format_args!("{self}"), style, align, paint);
            }
        }
    )*};
}

impl_display_label_value! {
    bool: 5;
    char: 4;
    u128: 39;
    i128: 40;
    f32: DEFAULT_FLOAT_RESERVE;
    f64: DEFAULT_FLOAT_RESERVE;
}

/// A cell field inside a [`State`] struct that [`Label::of`] can read directly
/// in Measure and Paint: [`Local`], [`Latest`], [`Shared`], or [`Memo`].
///
/// Sealed: apps extend [`Label`] by implementing [`LabelValue`] for their own
/// value types.
pub trait LabelCell: sealed::Sealed + 'static {
    /// Default glyph reserve when [`Label::reserve`] is not explicitly set.
    const DEFAULT_RESERVE: u32;

    /// Measure the cell's current value in `style`, recording a Measure edge.
    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize;

    /// Paint the cell's current value at `at` in `style`, into `slot` when
    /// it has one, recording a Paint edge.
    #[expect(
        clippy::too_many_arguments,
        reason = "the paint call's own arguments, and the slot"
    )]
    fn paint_cell(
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

impl<T: LabelValue> sealed::Sealed for Local<T> {}
impl<T: LabelValue> LabelCell for Local<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;

    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.local(self).measure_value(cx, style)
    }

    fn paint_cell(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        paint_value_in(rd.local(self), cx, at, style, align, paint, slot);
    }
}

impl<T: LabelValue + Words> sealed::Sealed for Latest<T> {}
impl<T: LabelValue + Words> LabelCell for Latest<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;

    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.latest(self).measure_value(cx, style)
    }

    fn paint_cell(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        paint_value_in(&rd.latest(self), cx, at, style, align, paint, slot);
    }
}

impl<T: LabelValue + Send + Sync> sealed::Sealed for Shared<T> {}
impl<T: LabelValue + Send + Sync> LabelCell for Shared<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;

    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.shared(self).measure_value(cx, style)
    }

    fn paint_cell(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        paint_value_in(rd.shared(self), cx, at, style, align, paint, slot);
    }
}

impl<T: LabelValue> sealed::Sealed for Memo<T> {}
impl<T: LabelValue> LabelCell for Memo<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;

    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.memo(self).measure_value(cx, style)
    }

    fn paint_cell(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        paint_value_in(rd.memo(self), cx, at, style, align, paint, slot);
    }
}

/// Where a [`Label`] obtains its text in Measure and Paint.
///
/// Sealed: construct labels with [`Label::text`], [`Label::of`], or
/// [`Label::memo`], and implement [`LabelValue`] for custom displayed values.
pub trait LabelSource: sealed::Sealed + PartialEq + Send + 'static {
    /// Measure the source's text in `style`.
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize;

    /// Paint the source's text anchored at `at` in `style`, aligned by `align`,
    /// tinted with `paint`, into `slot` when it has one.
    #[expect(
        clippy::too_many_arguments,
        reason = "the paint call's own arguments, and the slot"
    )]
    fn paint_source(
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

/// What [`Label::of`] binds: a cell field's [`Lens`], or the [`LensAt`] of
/// one element of an array of cells. Sealed.
pub trait LabelLens: LabelSource + Copy {
    /// The cell it reaches.
    type Cell: LabelCell;
}

impl<S: State, C: LabelCell> LabelLens for Lens<S, C> {
    type Cell = C;
}

impl<S: State, C: LabelCell> LabelLens for LensAt<S, C> {
    type Cell = C;
}

impl sealed::Sealed for Text {}
impl LabelSource for Text {
    fn measure_source(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        self.measure_value(cx, style)
    }

    fn paint_source(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        paint_value_in(self, cx, at, style, align, paint, slot);
    }
}

impl<S: State, C: LabelCell> sealed::Sealed for Lens<S, C> {}
impl<S: State, C: LabelCell> LabelSource for Lens<S, C> {
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.field(*self).measure_cell(rd, cx, style)
    }

    fn paint_source(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.field(*self)
            .paint_cell(rd, cx, at, style, align, paint, slot);
    }
}

impl<S: State, C: LabelCell> sealed::Sealed for LensAt<S, C> {}
impl<S: State, C: LabelCell> LabelSource for LensAt<S, C> {
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.field_at(*self).measure_cell(rd, cx, style)
    }

    fn paint_source(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.field_at(*self)
            .paint_cell(rd, cx, at, style, align, paint, slot);
    }
}

impl<T: LabelValue> LabelSource for Memo<T> {
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        self.measure_cell(rd, cx, style)
    }

    fn paint_source(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        self.paint_cell(rd, cx, at, style, align, paint, slot);
    }
}

/// A themed text leaf widget.
///
/// Construct with [`Label::text`], [`Label::of`], or [`Label::memo`], then
/// optionally refine with [`Self::ink`], [`Self::align`], [`Self::reserve`],
/// and [`Self::fixed_chars`] or [`Self::fixed_like`].
///
/// ```
/// use kui_core::layout::Align2;
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{Label, Token};
///
/// let mut styles = DeclaredStyles::new();
/// let body = styles.declare(&TextStyle::default().font_size(14.0));
///
/// let lbl = Label::text("Status", body)
///     .ink(Token::Muted)
///     .align(Align2::RIGHT_CENTER);
/// assert_eq!(lbl.source.as_str(), "Status");
/// assert_eq!(lbl.ink, Token::Muted);
/// assert_eq!(lbl.align, Align2::RIGHT_CENTER);
/// assert_eq!(lbl.reserve_glyphs, 6);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label<Source = Text> {
    /// Text source: prop [`Text`], a cell's [`Lens`], or [`Memo`].
    pub source: Source,
    /// Declared text style id (`DeclaredStyles::declare`).
    pub style: StyleId,
    /// Theme ink token (default [`Token::Text`]); [`Token::Clear`] draws
    /// nothing while preserving layout measurement.
    pub ink: Token,
    /// Alignment of the shaped text within the label's committed box (default
    /// [`Align2::LEFT_TOP`]).
    pub align: Align2,
    /// Glyph count reserved in the node's segment (`RecordReserve::glyph_run`).
    pub reserve_glyphs: u32,
    /// The figures the label's box holds whatever its value
    /// ([`Self::fixed_chars`]); `0` measures the value.
    pub fixed_chars: u8,
    /// The text a slot's width is measured from ([`Self::fixed_like`]):
    /// ASCII, of `fixed_chars` bytes. Empty: `fixed_chars` zeros.
    pub template: &'static str,
}

impl Label<Text> {
    /// A prop-bound label showing `'static` or pointer-shared [`Text`] in
    /// `style`. Reserves one glyph per byte of `text` and updates its reserve
    /// automatically on unequal rebind.
    #[must_use]
    pub fn text(text: impl Into<Text>, style: StyleId) -> Self {
        let source = text.into();
        let reserve_glyphs = u32::try_from(source.len()).unwrap_or(u32::MAX);
        Self {
            source,
            style,
            ink: Token::Text,
            align: Align2::LEFT_TOP,
            reserve_glyphs,
            fixed_chars: 0,
            template: "",
        }
    }

    /// A leaf-reading label that reads a state cell (`Local`, `Latest`,
    /// `Shared`, or `Memo`) directly in Measure and Paint, through the
    /// cell's [`Lens`] (`AppState::count(st)`, which `state!` makes) or one
    /// element's [`LensAt`] (`AppState::rows_at(st, k)`). Updates to that
    /// cell re-run only this label's Measure and Paint (`0` Builds on the
    /// enclosing component), and with [`Self::fixed_chars`] only its Paint.
    #[must_use]
    pub const fn of<L: LabelLens>(cell: L, style: StyleId) -> Label<L> {
        Label {
            source: cell,
            style,
            ink: Token::Text,
            align: Align2::LEFT_TOP,
            reserve_glyphs: L::Cell::DEFAULT_RESERVE,
            fixed_chars: 0,
            template: "",
        }
    }

    /// A leaf-reading label bound directly to a [`Memo`]. When the memo holds
    /// [`InlineText`] (or another `PartialEq` value), sub-precision input ticks
    /// backdate inside the memo and run `0` Build, `0` Measure, and `0` Paint.
    #[must_use]
    pub const fn memo<T: LabelValue>(memo: Memo<T>, style: StyleId) -> Label<Memo<T>> {
        Label {
            source: memo,
            style,
            ink: Token::Text,
            align: Align2::LEFT_TOP,
            reserve_glyphs: T::DEFAULT_RESERVE,
            fixed_chars: 0,
            template: "",
        }
    }
}

impl<Source> Label<Source> {
    /// Set the theme ink [`Token`] (default [`Token::Text`]).
    #[must_use]
    pub const fn ink(mut self, ink: Token) -> Self {
        self.ink = ink;
        self
    }

    /// Set the text alignment inside the label's committed box (default
    /// [`Align2::LEFT_TOP`]).
    #[must_use]
    pub const fn align(mut self, align: Align2) -> Self {
        self.align = align;
        self
    }

    /// Override the segment's glyph reserve count (`RecordReserve::glyph_run`),
    /// sizing steady-state storage upfront so updates never over-reserve or
    /// move chunks.
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }

    /// Hold `chars` figures (at most [`MAX_NUM_BYTES`]) whatever the value:
    /// for a live figure in a numeric style. Measure reserves the width of
    /// `chars` zeros (a tabular face's figure width), or of the overflow
    /// mark when that is wider, and reads nothing of the source, so a tick
    /// re-runs Paint alone. A value of at most `chars` characters draws
    /// unbounded, whole even in a parent narrower than the slot; one of more
    /// draws the mark `####` (cut to a narrower slot) in [`Token::Warning`]
    /// ink instead: a number never ellipsizes. Characters are counted as
    /// [`LabelSlot::fits`] counts them (Unicode scalar values), and a value
    /// the numeric table places must also fit by width: within the slot's
    /// room ([`LabelSlot::room`]), the widest of its zeros, its mark and the
    /// label's box. The width rule counts on tabular figures (no digit wider
    /// than `0`, as in the bundled Plex Sans).
    ///
    /// Sizing a slot by count, in Plex Sans: a value with no `%` that fits
    /// by count fits by width; add one figure for a `%`, which is wider than
    /// a figure. Below 1.5x and up to 24 px, figures snap to whole pixels,
    /// so a value just under its slot's width can fit at 2x and not at 1x
    /// (`+0.42%` in a slot of 6 at 14 pt draws the mark at 1x and fits at
    /// 2x): size a slot for the smallest scale the app runs at, or by the
    /// widest value it shows with [`Self::fixed_like`].
    ///
    /// KUI's text and number values check their length; a foreign
    /// [`LabelValue`] that keeps the default [`LabelValue::paint_in_slot`]
    /// draws as its [`LabelValue::paint_value`] does, never the mark. Sets
    /// the glyph reserve to `chars`; a later [`Self::reserve`] changes it.
    /// `0` measures the value again and leaves the glyph reserve as it is.
    /// It replaces a [`Self::fixed_like`] template.
    #[must_use]
    pub const fn fixed_chars(mut self, chars: u8) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "MAX_NUM_BYTES is 48")]
        let chars = if chars as usize > MAX_NUM_BYTES {
            MAX_NUM_BYTES as u8
        } else {
            chars
        };
        self.fixed_chars = chars;
        self.template = "";
        if chars > 0 {
            self.reserve_glyphs = chars as u32;
        }
        self
    }

    /// Hold a slot as wide as `template` whatever the value: its widest
    /// value, `"+000.00%"` for a signed percent with two decimals. Measure
    /// places the template from the numeric table, as Paint places a value,
    /// so a value fits by width when it is no wider than the template (or
    /// the overflow mark, or the label's box, when wider), at every scale:
    /// `+12.34%` and `-99.99%` fit `"+000.00%"`, with no figure guessed for
    /// the `%`. A value fits by count when it has at most as many characters
    /// as the template. Otherwise as [`Self::fixed_chars`] of the template's
    /// length, which this sets, with the glyph reserve; an empty template
    /// is no slot.
    ///
    /// The width rule is the numeric table's: a value with a character the
    /// table does not place (`$`, a letter) is shaped and fits by count
    /// alone, as in [`Self::fixed_chars`], and a template with one is
    /// measured shaped.
    ///
    /// # Panics
    ///
    /// When `template` is not ASCII or is longer than [`MAX_NUM_BYTES`]
    /// bytes (at compile time in a `const`).
    #[must_use]
    pub const fn fixed_like(mut self, template: &'static str) -> Self {
        assert!(
            template.is_ascii() && template.len() <= MAX_NUM_BYTES,
            "a slot's template is ASCII, of at most MAX_NUM_BYTES bytes"
        );
        #[expect(clippy::cast_possible_truncation, reason = "at most MAX_NUM_BYTES, 48")]
        let chars = template.len() as u8;
        self.fixed_chars = chars;
        self.template = template;
        if chars > 0 {
            self.reserve_glyphs = chars as u32;
        }
        self
    }
}

/// What a slot of `chars` characters is measured from: `template`, or
/// `chars` zeros (a tabular face's figure width) when it is empty (or is
/// not a [`Num`]'s ASCII, which only a hand-set field can be).
fn slot_template(chars: u8, template: &str) -> Num {
    const ZEROS: [u8; MAX_NUM_BYTES] = [b'0'; MAX_NUM_BYTES];
    let text = if template.is_empty() {
        None
    } else {
        NumBuf::from_ascii(template.as_bytes())
    };
    let text = text.unwrap_or_else(|| {
        NumBuf::from_ascii(&ZEROS[..usize::from(chars).min(MAX_NUM_BYTES)])
            .expect("ASCII within MAX_NUM_BYTES")
    });
    Num::from_buf(text)
}

impl<Source: LabelSource> Widget for Label<Source> {
    type Body = LabelBody<Source>;

    fn spec(&self) -> MountSpec {
        let glyphs = if self.ink == Token::Clear {
            0
        } else {
            self.reserve_glyphs
        };
        MountSpec {
            reserve: RecordReserve::NONE.glyph_run(glyphs),
            ..MountSpec::new(kinds::LABEL).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> LabelBody<Source> {
        LabelBody(PhantomData, Cell::new(0.0))
    }
}

/// [`Label`]'s body: Measure and Paint only.
///
/// It keeps the width its Measure reserved for a slot, in points, for
/// Paint's fit ([`LabelSlot::room`]): it depends only on the slot, the
/// style, the scale and whether the style's numeric table has landed, and
/// Measure runs again when one of them changes.
pub struct LabelBody<Source = Text>(PhantomData<fn() -> Source>, Cell<f32>);

impl<Source: LabelSource> Body for LabelBody<Source> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let label = rd.widget::<Label<Source>>();
        let measured = if label.fixed_chars == 0 {
            label.source.measure_source(rd, cx, label.style)
        } else {
            // The slot, not the value: Measure reads nothing of the source.
            let template = slot_template(label.fixed_chars, label.template);
            let template = cx.numeric(template, label.style);
            // `#` is wider than a figure in most faces: the slot holds the
            // mark too, and measuring it shapes it now (unbounded, as Paint
            // draws it), so the frame that first draws it finds it in the
            // shape cache, unless the cache has evicted it since.
            let mark = cx.numeric(mark_num(label.fixed_chars), label.style);
            let reserved = template.size.width.max(mark.size.width);
            // Paint's room: the layout may give the label less than this.
            self.1.set(reserved);
            TextSize {
                size: Size {
                    width: reserved,
                    ..template.size
                },
                ..template
            }
        };
        let size = cx.constraints().constrain(measured.size);
        if let Some(baseline) = measured.first_baseline {
            let shift_y = match label.align.vertical {
                Align::Min => 0.0,
                Align::Center => (size.height - measured.size.height) * 0.5,
                Align::Max => size.height - measured.size.height,
            };
            cx.set_baseline((baseline + shift_y).max(0.0));
        }
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let label = rd.widget::<Label<Source>>();
        let look = label.look;
        // Require an installed theme or sealed look without subscribing to any
        // feel cell: scheme/palette switches update via the palette, and feel
        // switches skip us entirely.
        look.assert_themed();
        if label.ink == Token::Clear {
            return;
        }
        let paint = look.paint(label.ink);
        let size = cx.size();
        let slot = if label.fixed_chars == 0 {
            LabelSlot::NONE
        } else {
            LabelSlot {
                chars: label.fixed_chars,
                mark: look.paint(Token::Warning),
                // In a parent narrower than the slot the box is narrower
                // than what Measure reserved; the reservation holds.
                room: size.width.max(self.1.get()),
            }
        };
        let at = [
            label.align.horizontal.to_factor() * size.width,
            label.align.vertical.to_factor() * size.height,
        ];
        label
            .source
            .paint_source(rd, cx, at, label.style, label.align, paint, slot);
    }
}
