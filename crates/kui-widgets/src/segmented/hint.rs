//! [`Hint`]: a standalone or embedded keycap hint widget drawn through
//! [`Part::HINT`].
//!
//! Draws the active theme feel's [`Part::HINT`] recipe (`State::Idle` by
//! default, [`State::Disabled`] interlock look when its action is disabled per
//! `MT-D6 Q3`) with text read from a static [`Text`], cell `Lens`/`LensAt`,
//! or [`Memo`]. Cell updates repaint only the `Hint` node (and with
//! [`Hint::fixed_chars`], run `0` Measure as well).

use std::marker::PhantomData;

use kui_core::layout::{Align2, Size, device_px};
use kui_core::node::{MountSpec, NodeFlags};
use kui_core::numeric::{MAX_NUM_BYTES, Num, NumBuf};
use kui_core::phase::{Body, MeasureCx, Memo, PaintCx, Rd, lane};
use kui_text::StyleId;

use crate::control::chrome_px;
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::label::{LabelCell, LabelLens, LabelSlot, LabelSource, LabelValue};
use crate::look::WidgetProps;
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

use super::sources::BoolSource;

/// Keycap hint widget: renders a compact key label inside [`Part::HINT`].
///
/// Use standalone (`ui.add(Hint::of(cell, style))`) or pass a slice to
/// [`super::Segmented::hints`].
///
/// ```
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::Hint;
///
/// let mut styles = DeclaredStyles::new();
/// let style = styles.declare(&TextStyle::default().font_size(11.0));
/// let h = Hint::text("B", style).disabled(true);
/// assert_eq!(h.source.as_str(), "B");
/// assert!(h.disabled);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint<Source = Text, Dis = bool> {
    /// Keycap label source: static [`Text`], cell lens, or [`Memo`].
    pub source: Source,
    /// Declared text style for the keycap label.
    pub style: StyleId,
    /// Disabled state source (static `bool` or cell lens), read in Paint only.
    pub disabled: Dis,
    /// Glyph count reserved in the node's render segment.
    pub reserve_glyphs: u32,
    /// Optional fixed character count reserved at Measure (`0` measures the
    /// live text).
    pub fixed_chars: u8,
}

impl Hint<Text, bool> {
    /// A static keycap hint showing `text` in `style`.
    #[must_use]
    pub fn text(text: impl Into<Text>, style: StyleId) -> Self {
        let source = text.into();
        let reserve_glyphs = u32::try_from(source.len()).unwrap_or(u32::MAX);
        Self {
            source,
            style,
            disabled: false,
            reserve_glyphs,
            fixed_chars: 0,
        }
    }

    /// A cell-backed keycap hint reading `cell` (`Lens` or `LensAt` over
    /// `Local`, `Latest`, `Shared`, or `Memo`, e.g. `Local<InlineText<8>>`).
    #[must_use]
    pub const fn of<L: LabelLens>(cell: L, style: StyleId) -> Hint<L, bool> {
        Hint {
            source: cell,
            style,
            disabled: false,
            reserve_glyphs: L::Cell::DEFAULT_RESERVE,
            fixed_chars: 0,
        }
    }

    /// A memo-backed keycap hint reading `memo` directly in Measure and Paint.
    #[must_use]
    pub const fn memo<T: LabelValue>(memo: Memo<T>, style: StyleId) -> Hint<Memo<T>, bool> {
        Hint {
            source: memo,
            style,
            disabled: false,
            reserve_glyphs: T::DEFAULT_RESERVE,
            fixed_chars: 0,
        }
    }
}

impl<Source, Dis> Hint<Source, Dis> {
    /// Mark the keycap disabled from a static `bool` or cell lens (`Local`,
    /// `Latest`, or `Shared`), read in Paint only (`Part::HINT`'s
    /// [`State::Disabled`] look).
    #[must_use]
    pub fn disabled<D: BoolSource>(self, disabled: D) -> Hint<Source, D> {
        Hint {
            source: self.source,
            style: self.style,
            disabled,
            reserve_glyphs: self.reserve_glyphs,
            fixed_chars: self.fixed_chars,
        }
    }

    /// Override the segment glyph reserve count (`RecordReserve::glyph_run`).
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }

    /// Reserve width for `chars` tabular characters at Measure so live keycap
    /// updates run `0` Measure and repaint only this hint.
    #[must_use]
    pub const fn fixed_chars(mut self, chars: u8) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "MAX_NUM_BYTES is 48")]
        let chars = if chars as usize > MAX_NUM_BYTES {
            MAX_NUM_BYTES as u8
        } else {
            chars
        };
        self.fixed_chars = chars;
        if chars > 0 && self.reserve_glyphs < chars as u32 {
            self.reserve_glyphs = chars as u32;
        }
        self
    }
}

/// A `Num` consisting of `chars` `'0'` digits for tabular slot measurement.
pub(crate) fn zeros_num(chars: u8) -> Num {
    const ZEROS: [u8; MAX_NUM_BYTES] = [b'0'; MAX_NUM_BYTES];
    let n = usize::from(chars).clamp(1, MAX_NUM_BYTES);
    let buf = NumBuf::from_ascii(&ZEROS[..n]).expect("ASCII zeros fit MAX_NUM_BYTES");
    Num::from_buf(buf)
}

impl<Source: LabelSource, Dis: BoolSource> Widget for Hint<Source, Dis> {
    type Body = HintBody<Source, Dis>;

    fn spec(&self) -> MountSpec {
        let chassis = Part::HINT.chassis();
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: chassis.reserve.glyph_run(self.reserve_glyphs),
            rows: chassis.rows,
            ..MountSpec::new(kinds::HINT).segment(chassis.segment)
        }
    }

    fn make() -> HintBody<Source, Dis> {
        HintBody(PhantomData)
    }
}

/// [`Hint`]'s body: Measure and Paint only (non-interactive).
pub struct HintBody<Source = Text, Dis = bool>(PhantomData<fn() -> (Source, Dis)>);

impl<Source: LabelSource, Dis: BoolSource> Body for HintBody<Source, Dis> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let hint = rd.widget::<Hint<Source, Dis>>();
        let layout = hint.look.layout(rd, Part::HINT);
        let measured = if hint.fixed_chars == 0 {
            hint.source.measure_source(rd, cx, hint.style)
        } else {
            cx.numeric(zeros_num(hint.fixed_chars), hint.style)
        };
        let (insets, scale) = (layout.insets, cx.scale());
        let content_w =
            (device_px(measured.size.width, scale) + chrome_px(insets, 0.0, scale)) as f32 / scale;
        let raw = Size::new(
            content_w.max(layout.min.width),
            (measured.size.height + insets.top + insets.bottom).max(layout.min.height),
        );
        let size = cx.constraints().constrain(raw);
        if let Some(first_baseline) = measured.first_baseline {
            let center_y = insets.top + 0.5 * (size.height - insets.top - insets.bottom);
            cx.set_baseline((center_y - 0.5 * measured.size.height + first_baseline).max(0.0));
        }
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let hint = rd.widget::<Hint<Source, Dis>>();
        let look = hint.look;
        let recipe = look.recipe(rd, Part::HINT, Finish::Neutral);
        let state = if hint.disabled.read_bool(rd) {
            State::Disabled
        } else {
            State::Idle
        };
        let ink = paint_part(
            cx,
            look,
            PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]),
        );
        if ink == Token::Clear {
            return;
        }
        let insets = look.layout(rd, Part::HINT).insets;
        let center_x = insets.left + 0.5 * (size.width - insets.left - insets.right).max(0.0);
        let center_y = insets.top + 0.5 * (size.height - insets.top - insets.bottom).max(0.0);
        hint.source.paint_source(
            rd,
            cx,
            [center_x, center_y],
            hint.style,
            Align2::CENTER_CENTER,
            look.paint(ink),
            LabelSlot::NONE,
        );
    }
}
