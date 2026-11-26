//! [`Divider`]: a 1-pt theme-token rule drawn via [`PaintCx::draw_line`].

use kui_core::layout::{Axis, Size};
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, Rd, lane};
use kui_records::KindId;

use crate::look::WidgetProps;
use crate::theme::Token;
use crate::widget::Widget;
use crate::{kinds, non_negative};

/// One line record, reserved at mount so Paint never grows a buffer.
const RESERVE: RecordReserve = RecordReserve::NONE.records(KindId::Line, 1);

/// A themed hairline rule drawn with [`PaintCx::draw_line`], snapped cleanly
/// to the device pixel grid.
///
/// Horizontal by default ([`Axis::Row`]: spans its bounded width and takes
/// `thickness` height); [`Divider::vertical`] ([`Axis::Column`]) spans its
/// bounded height and takes `thickness` width. Positive thicknesses snap in
/// Measure to whole device pixels with a 1-device-pixel floor
/// (`(thickness * scale).round().max(1.0) / scale`), matching the snapped line
/// width [`PaintCx::draw_line`] draws so thin dividers never overdraw a sibling.
///
/// Under an unbounded cross axis (for example, [`Divider::vertical`] inside a
/// row under an unbounded column), its span falls back to `constraints.min`
/// (usually `0.0`) and draws nothing: give the enclosing row a bounded height
/// when placing a vertical divider.
///
/// Its colour always comes from a theme [`Token`] (default [`Token::Hairline`]),
/// never a literal colour, so a scheme switch updates dividers through the
/// palette without re-recording and a feel switch runs no lane on them.
///
/// ```
/// use kui_core::layout::Axis;
/// use kui_widgets::{Divider, Token};
///
/// let h = Divider::horizontal();
/// assert_eq!(h.axis, Axis::Row);
/// assert_eq!(h.token, Token::Hairline);
/// assert_eq!(h.thickness, 1.0);
///
/// let v = Divider::vertical().token(Token::Seam).inset(8.0);
/// assert_eq!(v.axis, Axis::Column);
/// assert_eq!((v.start_inset, v.end_inset), (8.0, 8.0));
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Divider {
    /// Direction the line runs: [`Axis::Row`] (horizontal) or
    /// [`Axis::Column`] (vertical).
    pub axis: Axis,
    /// Theme token resolved through the node's [`crate::Look`].
    pub token: Token,
    /// Stroke thickness in logical points (default `1.0`).
    pub thickness: f32,
    /// Leading gap along the line in logical points.
    pub start_inset: f32,
    /// Trailing gap along the line in logical points.
    pub end_inset: f32,
}

impl Default for Divider {
    fn default() -> Self {
        Self::horizontal()
    }
}

impl Divider {
    /// A horizontal 1-pt [`Token::Hairline`] divider.
    #[must_use]
    pub const fn horizontal() -> Self {
        Self {
            axis: Axis::Row,
            token: Token::Hairline,
            thickness: 1.0,
            start_inset: 0.0,
            end_inset: 0.0,
        }
    }

    /// A vertical 1-pt [`Token::Hairline`] divider.
    #[must_use]
    pub const fn vertical() -> Self {
        Self {
            axis: Axis::Column,
            token: Token::Hairline,
            thickness: 1.0,
            start_inset: 0.0,
            end_inset: 0.0,
        }
    }

    /// With theme token `token`.
    #[must_use]
    pub const fn token(mut self, token: Token) -> Self {
        self.token = token;
        self
    }

    /// With stroke thickness `thickness` logical points.
    #[must_use]
    pub const fn thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness;
        self
    }

    /// With symmetric leading and trailing `inset` along the line.
    #[must_use]
    pub const fn inset(mut self, inset: f32) -> Self {
        self.start_inset = inset;
        self.end_inset = inset;
        self
    }

    /// With leading `start` and trailing `end` insets along the line.
    #[must_use]
    pub const fn insets(mut self, start: f32, end: f32) -> Self {
        self.start_inset = start;
        self.end_inset = end;
        self
    }
}

impl Widget for Divider {
    type Body = DividerBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RESERVE,
            ..MountSpec::new(kinds::DIVIDER).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> DividerBody {
        DividerBody
    }
}

/// [`Divider`]'s zero-sized body.
pub struct DividerBody;

impl Body for DividerBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let divider = rd.widget::<Divider>();
        let thickness = non_negative(divider.thickness);
        let drawn_thickness = if thickness > 0.0 {
            let scale = cx.scale();
            (thickness * scale).round().max(1.0) / scale
        } else {
            0.0
        };
        let c = cx.constraints();
        let span = |min: f32, max: f32| if max.is_finite() { max } else { min };
        let raw = match divider.axis {
            Axis::Row => Size::new(span(c.min.width, c.max.width), drawn_thickness),
            Axis::Column => Size::new(drawn_thickness, span(c.min.height, c.max.height)),
        };
        c.constrain(raw)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let divider = rd.widget::<Divider>();
        let look = divider.look;
        // Require an installed theme or sealed look without subscribing to any
        // feel cell: scheme switches update via the palette, and feel switches
        // skip us.
        look.assert_themed();
        let thickness = non_negative(divider.thickness);
        if thickness <= 0.0 || divider.token == Token::Clear {
            return;
        }
        let size = cx.size();
        let start = non_negative(divider.start_inset);
        let end_inset = non_negative(divider.end_inset);
        let paint = look.paint(divider.token);
        match divider.axis {
            Axis::Row => {
                let x1 = size.width - end_inset;
                if start < x1 && size.height > 0.0 {
                    let y = size.height * 0.5;
                    cx.draw_line([start, y], [x1, y], thickness, paint);
                }
            }
            Axis::Column => {
                let y1 = size.height - end_inset;
                if start < y1 && size.width > 0.0 {
                    let x = size.width * 0.5;
                    cx.draw_line([x, start], [x, y1], thickness, paint);
                }
            }
        }
    }
}
