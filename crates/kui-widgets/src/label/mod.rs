//! [`Label`]: a themed text leaf widget with prop, cell, and memo sources.
//!
//! A [`Label`] draws one text string in a declared [`StyleId`], tinted by a
//! theme [`Token`] (default [`Token::Text`], never a literal colour) and
//! aligned inside its box by [`Align2`] (default [`Align2::LEFT_TOP`]).
//!
//! Three constructors match the three lifetimes of text in KUI:
//! - [`Label::text`]: prop-bound `'static` or pointer-shared [`Text`].
//! - [`Label::of`]: reads a state cell ([`Local`], [`Latest`], [`Shared`] or
//!   [`Memo`]) directly in Measure and Paint via a selector `fn(&S) -> &C`
//!   compared with [`std::ptr::fn_addr_eq`], so a ticking value re-runs only
//!   that label's Measure and Paint (`0` Builds on the enclosing component).
//! - [`Label::memo`]: reads a [`Memo<T>`] directly in Measure and Paint; when
//!   paired with [`InlineText`], sub-precision ticks backdate in the memo and
//!   run `0` Build, `0` Measure, and `0` Paint.
//!
//! `Label` requires an installed theme (`Look::scope()`), subscribes to no
//! feel cells (feel switches skip it), and resolves ink through the palette
//! (scheme and palette switches update it with `0` lane runs).

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use kui_core::cells::{ByPtr, Latest, Local, Shared, Words};
use kui_core::layout::{Align, Align2, Size};
use kui_core::node::{MountSpec, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, Memo, PaintCx, Rd, State, StateId, TextSize, lane};
use kui_records::Paint;
use kui_text::StyleId;

use crate::look::WidgetProps;
use crate::text::{InlineText, Text};
use crate::theme::Token;
use crate::widget::Widget;

/// The label's node kind.
const KIND: NodeKind = NodeKind::new(4);

/// Default glyph reserve for dynamic cell/memo text whose maximum byte length
/// is not statically known (e.g. `Local<String>`).
///
/// Callers showing longer strings pass [`Label::reserve`] so steady updates
/// never exceed reserve.
pub const DEFAULT_DYNAMIC_RESERVE: u32 = 64;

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
        }
    )*};
}

impl_display_label_value! {
    bool: 5;
    char: 4;
    u8: 3;
    u16: 5;
    u32: 10;
    u64: 20;
    u128: 39;
    usize: 20;
    i8: 4;
    i16: 6;
    i32: 11;
    i64: 20;
    i128: 40;
    isize: 20;
    f32: 32;
    f64: 32;
}

/// A cell field inside a [`State`] struct that [`Label::of`] can read directly
/// in Measure and Paint: [`Local`], [`Latest`], [`Shared`], or [`Memo`].
pub trait LabelCell: 'static {
    /// Default glyph reserve when [`Label::reserve`] is not explicitly set.
    const DEFAULT_RESERVE: u32;

    /// Measure the cell's current value in `style`, recording a Measure edge.
    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize;

    /// Paint the cell's current value at `at` in `style`, recording a Paint
    /// edge.
    fn paint_cell(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    );
}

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
    ) {
        rd.local(self).paint_value(cx, at, style, align, paint);
    }
}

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
    ) {
        rd.latest(self).paint_value(cx, at, style, align, paint);
    }
}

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
    ) {
        rd.shared(self).paint_value(cx, at, style, align, paint);
    }
}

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
    ) {
        rd.memo(self).paint_value(cx, at, style, align, paint);
    }
}

/// A leaf cell selector carried by [`Label::of`]: the state handle and a
/// selector function pointer compared by address via [`std::ptr::fn_addr_eq`].
pub struct CellSource<S, C> {
    state: StateId<S>,
    selector: fn(&S) -> &C,
}

impl<S, C> CellSource<S, C> {
    /// The state handle this source reads.
    #[must_use]
    pub const fn state(&self) -> StateId<S> {
        self.state
    }
}

impl<S, C> Clone for CellSource<S, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, C> Copy for CellSource<S, C> {}

impl<S, C> PartialEq for CellSource<S, C> {
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state && std::ptr::fn_addr_eq(self.selector, other.selector)
    }
}

impl<S, C> Eq for CellSource<S, C> {}

impl<S, C> fmt::Debug for CellSource<S, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CellSource")
            .field("state", &self.state)
            .field("selector", &(self.selector as *const ()))
            .finish()
    }
}

/// Where a [`Label`] obtains its text in Measure and Paint.
pub trait LabelSource: PartialEq + Send + 'static {
    /// Measure the source's text in `style`.
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize;

    /// Paint the source's text anchored at `at` in `style`, aligned by `align`,
    /// tinted with `paint`.
    fn paint_source(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    );
}

impl LabelSource for Text {
    fn measure_source(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        cx.text(self.as_str(), style)
    }

    fn paint_source(
        &self,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        cx.text_str(at, self.as_str(), style, align, paint);
    }
}

impl<S: State, C: LabelCell> LabelSource for CellSource<S, C> {
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        let cell = (self.selector)(rd.state(self.state));
        cell.measure_cell(rd, cx, style)
    }

    fn paint_source(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        let cell = (self.selector)(rd.state(self.state));
        cell.paint_cell(rd, cx, at, style, align, paint);
    }
}

impl<T: LabelValue> LabelSource for Memo<T> {
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.memo(self).measure_value(cx, style)
    }

    fn paint_source(
        &self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        rd.memo(self).paint_value(cx, at, style, align, paint);
    }
}

/// A themed text leaf widget.
///
/// Construct with [`Label::text`], [`Label::of`], or [`Label::memo`], then
/// optionally refine with [`Self::ink`], [`Self::align`], and
/// [`Self::reserve`].
///
/// ```
/// use kui_core::layout::Align2;
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{Label, Token};
///
/// let mut styles = DeclaredStyles::new();
/// let body = styles.declare(&TextStyle::default().font_size(14.0));
///
/// let lbl = Label::text("Spread", body)
///     .ink(Token::Muted)
///     .align(Align2::RIGHT_CENTER);
/// assert_eq!(lbl.source.as_str(), "Spread");
/// assert_eq!(lbl.ink, Token::Muted);
/// assert_eq!(lbl.align, Align2::RIGHT_CENTER);
/// assert_eq!(lbl.reserve_glyphs, 6);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label<Source = Text> {
    /// Text source: prop [`Text`], leaf [`CellSource`], or [`Memo`].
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
        }
    }

    /// A leaf-reading label that reads a state cell (`Local`, `Latest`,
    /// `Shared`, or `Memo`) directly in Measure and Paint. Updates to that cell
    /// re-run only this label's Measure and Paint (`0` Builds on the enclosing
    /// component).
    #[must_use]
    pub const fn of<S: State, C: LabelCell>(
        state: StateId<S>,
        selector: fn(&S) -> &C,
        style: StyleId,
    ) -> Label<CellSource<S, C>> {
        Label {
            source: CellSource { state, selector },
            style,
            ink: Token::Text,
            align: Align2::LEFT_TOP,
            reserve_glyphs: C::DEFAULT_RESERVE,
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
            ..MountSpec::new(KIND).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> LabelBody<Source> {
        LabelBody(PhantomData)
    }
}

/// [`Label`]'s zero-sized body: Measure and Paint only.
pub struct LabelBody<Source = Text>(PhantomData<fn() -> Source>);

impl<Source: LabelSource> Body for LabelBody<Source> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let label = rd.widget::<Label<Source>>();
        let measured = label.source.measure_source(rd, cx, label.style);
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
        // Require an installed theme without subscribing to any feel cell:
        // scheme/palette switches update via the palette, and feel switches
        // skip us entirely.
        let _ = look.scope();
        if label.ink == Token::Clear {
            return;
        }
        let paint = look.paint(label.ink);
        let size = cx.size();
        let at = [
            label.align.horizontal.to_factor() * size.width,
            label.align.vertical.to_factor() * size.height,
        ];
        label
            .source
            .paint_source(rd, cx, at, label.style, label.align, paint);
    }
}
