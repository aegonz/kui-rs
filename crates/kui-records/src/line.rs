//! The line record: one anti-aliased segment with caps and an optional
//! dash, for UI strokes, grid lines, the crosshair and drawings. Indicator
//! lines are a series kind, never this record: at 32 B a point they would
//! be eight times the 4 B series points.

use std::mem::offset_of;

use bytemuck::{Pod, Zeroable};

use crate::color::{Paint, Paint32};
use crate::flags;
use crate::handles::RowIndex;

/// A line segment, 32 bytes, alignment 16.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `ab` | a.x, a.y, b.x, b.y in local units |
/// | 16 | `width` | local units, or device px under `PIXEL_FIXED` |
/// | 20 | `color` | colour word 0 |
/// | 24 | `row` | resolved-row index |
/// | 28 | `flags` | common bits; bits 8-9 the [`LineCap`]; bit 10 `LINE_SNAP_ON_SCALE`; bit 11 `LINE_BASELINE`; bits 16-23 the dash id (0 solid) |
///
/// The colour word and the flags are private: they change only through
/// the constructor and setters, which keep `LIT0` in step with the word.
///
/// How the renderer reads it:
/// - Without `PIXEL_FIXED` the stroke is the local stroke mapped by the
///   row: its width, caps and dashes scale with the row. With it the line
///   is stroked on the device between its transformed ends, `width` device
///   pixels wide.
/// - `SNAP` on a line horizontal or vertical on the device rounds its width
///   to whole pixels (halves up, at least 1), puts its centre on a pixel
///   centre (odd widths) or edge (even), and its ends on pixel edges. Its
///   width is the local width as the row stretches it across the line, so
///   under a row that stretches one axis much more than the other a square
///   or round cap could reach past the line's footprint: such a cap is
///   clamped to what the footprint holds (the local cap as the row
///   stretches it along the line, plus one pixel), and a round cap is then
///   an ellipse. Dashes keep their lengths in snapped widths.
/// - [`flags::LINE_SNAP_ON_SCALE`] snaps it only under a row on the
///   window's scale, as glyphs snap. [`flags::LINE_BASELINE`] hangs it
///   from a baseline at `a`'s height, horizontal at `b`'s: snapped, the
///   baseline goes to a pixel edge as a glyph's origin does, the line
///   keeps its device distance below it and its exact width. Text
///   decorations use both.
/// - A line with `a == b` draws its cap's shape: nothing for a butt cap, a
///   square or a disc otherwise.
/// - Dash lengths are in line widths; the pattern starts at `a`, and a dash
///   that starts before `b` stops there.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct LineRec {
    /// a.x, a.y, b.x, b.y in the local units of the record's row.
    pub ab: [f32; 4],
    /// The width.
    pub width: f32,
    pub(crate) color: Paint32,
    /// The resolved-row index.
    pub(crate) row: u32,
    pub(crate) flags: u32,
}

const _: () = {
    assert!(size_of::<LineRec>() == 32);
    assert!(offset_of!(LineRec, ab) == 0);
    assert!(offset_of!(LineRec, width) == 16);
    assert!(offset_of!(LineRec, color) == 20);
    assert!(offset_of!(LineRec, row) == 24);
    assert!(offset_of!(LineRec, flags) == 28);
};

/// How a line's ends are drawn, in its flag bits 8-9. Value 3 is reserved.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineCap {
    /// The line ends at its end points.
    Butt = 0,
    /// The line extends half its width past each end.
    Square = 1,
    /// Each end is a half disc.
    Round = 2,
}

impl LineRec {
    /// A solid butt-capped segment from `a` to `b`, drawn with `row`.
    pub const fn new(a: [f32; 2], b: [f32; 2], width: f32, color: Paint, row: RowIndex) -> Self {
        Self {
            ab: [a[0], a[1], b[0], b[1]],
            width,
            color: color.word(),
            row: row.get(),
            flags: color.apply_flag(0, 0),
        }
    }

    /// The same line with `cap`.
    pub const fn with_cap(mut self, cap: LineCap) -> Self {
        self.flags = (self.flags & !flags::LINE_CAP_MASK) | (cap as u32) << flags::LINE_CAP_SHIFT;
        self
    }

    /// The same line with dash table entry `dash` (0 is solid).
    pub const fn with_dash(mut self, dash: u8) -> Self {
        self.flags =
            (self.flags & !flags::LINE_DASH_MASK) | (dash as u32) << flags::LINE_DASH_SHIFT;
        self
    }

    /// The same line with the line `bits` added; only
    /// [`flags::LINE_SNAP_ON_SCALE`] and [`flags::LINE_BASELINE`] are
    /// taken.
    pub const fn with_line_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & (flags::LINE_SNAP_ON_SCALE | flags::LINE_BASELINE);
        self
    }

    /// The same line with the common `bits` added; only
    /// [`flags::SETTABLE`] bits are taken.
    pub const fn with_common_flags(mut self, bits: u32) -> Self {
        self.flags |= bits & flags::SETTABLE;
        self
    }

    /// The same line in `color`.
    pub const fn with_color(mut self, color: Paint) -> Self {
        self.color = color.word();
        self.flags = color.apply_flag(self.flags, 0);
        self
    }

    /// The colour word.
    pub const fn color(&self) -> Paint32 {
        self.color
    }

    /// The colour as paint chose it (`None` for a malformed palette word).
    pub const fn color_paint(&self) -> Option<Paint> {
        self.color.decode(self.flags & flags::LIT0 != 0)
    }

    /// The flags word.
    pub const fn flags(&self) -> u32 {
        self.flags
    }

    /// The cap, or `None` for the reserved value.
    pub const fn cap(&self) -> Option<LineCap> {
        match (self.flags & flags::LINE_CAP_MASK) >> flags::LINE_CAP_SHIFT {
            0 => Some(LineCap::Butt),
            1 => Some(LineCap::Square),
            2 => Some(LineCap::Round),
            _ => None,
        }
    }

    /// The dash id; 0 is solid.
    pub const fn dash(&self) -> u8 {
        ((self.flags & flags::LINE_DASH_MASK) >> flags::LINE_DASH_SHIFT) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_and_dash_use_their_own_bits() {
        let line = LineRec::new(
            [10.0, 20.0],
            [110.0, 20.0],
            10.0,
            Paint::slot(2),
            RowIndex::test(1),
        )
        .with_cap(LineCap::Round)
        .with_dash(200)
        .with_common_flags(flags::PIXEL_FIXED | flags::LIT0 | flags::COMMON_RESERVED);
        assert_eq!(line.cap(), Some(LineCap::Round));
        assert_eq!(line.dash(), 200);
        assert_eq!(
            line.flags() & flags::COMMON_MASK,
            flags::PIXEL_FIXED,
            "LIT0 and reserved bits are refused"
        );
        assert_eq!(line.color_paint(), Some(Paint::slot(2)));
        let line = line.with_cap(LineCap::Butt).with_dash(0);
        assert_eq!((line.cap(), line.dash()), (Some(LineCap::Butt), 0));
        assert_eq!(line.flags(), flags::PIXEL_FIXED);
        let hung = line.with_line_flags(u32::MAX);
        assert_eq!(
            hung.flags(),
            flags::PIXEL_FIXED | flags::LINE_SNAP_ON_SCALE | flags::LINE_BASELINE,
            "only the line bits are taken"
        );
        assert_eq!((hung.cap(), hung.dash()), (Some(LineCap::Butt), 0));
        let lit = line.with_color(Paint::Literal(kui_types::Color::RED));
        assert_eq!(
            lit.color_paint(),
            Some(Paint::Literal(kui_types::Color::RED))
        );
    }
}
