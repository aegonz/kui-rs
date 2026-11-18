//! What a record covers: its local bounds and a device-pixel pad, so a
//! run's footprint is computed while paint writes it and the drawing
//! thread never scans records.

use crate::f16;
use crate::flags;
use crate::line::{LineCap, LineRec};
use crate::quad::{QuadRec, QuadVariant};
use crate::record::Record;
use crate::reserved::{EffectRec, ImageRec, SpriteRec};

/// The anti-aliasing fringe every record may touch past its edge, in
/// device pixels.
pub const AA_PAD_PX: f32 = 1.0;

/// A record kind whose footprint follows from the record alone.
///
/// The footprint is the local box (x0, y0, x1, y1 in the units of the
/// record's row) grown, after the row's transform, by the device-pixel
/// pad. Glyphs and series draws are not `Footprint`: a glyph's extent
/// comes from its atlas slot and a series draw's from its range, so paint
/// gives their runs' bounds with [`crate::SegmentRecorder::push_with_bounds`].
pub trait Footprint: Record {
    /// The local box the record draws in, ordered (x0 <= x1, y0 <= y1).
    fn local_bounds(&self) -> [f32; 4];

    /// How far past the transformed local box the record draws, in device
    /// pixels: the anti-aliasing fringe plus any pixel-fixed extent.
    fn device_pad(&self) -> f32;
}

/// The ordered box of a rect given as two corners.
pub(crate) fn ordered([x0, y0, x1, y1]: [f32; 4]) -> [f32; 4] {
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

/// `rect` grown by `by` on every side.
fn grown([x0, y0, x1, y1]: [f32; 4], by: f32) -> [f32; 4] {
    [x0 - by, y0 - by, x1 + by, y1 + by]
}

/// The smallest box holding both.
pub(crate) fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn pixel_fixed(flags_word: u32) -> bool {
    flags_word & flags::PIXEL_FIXED != 0
}

impl QuadRec {
    /// How far a shadow reaches past its rect: the spread plus three
    /// sigma, where the Gaussian has fallen below 1/256 of its peak. 0 for
    /// a plain rect, whose border is inset.
    fn reach(&self) -> f32 {
        match self.variant() {
            Some(QuadVariant::Shadow) => {
                let (sigma, spread) = f16::unpack2(self.aux);
                (spread + 3.0 * sigma.abs()).max(0.0)
            }
            _ => 0.0,
        }
    }
}

impl Footprint for QuadRec {
    fn local_bounds(&self) -> [f32; 4] {
        let rect = ordered(self.rect);
        if pixel_fixed(self.flags) {
            rect
        } else {
            grown(rect, self.reach())
        }
    }

    fn device_pad(&self) -> f32 {
        if pixel_fixed(self.flags) {
            AA_PAD_PX + self.reach()
        } else {
            AA_PAD_PX
        }
    }
}

impl LineRec {
    /// How far the stroke reaches from the segment: half the width, and
    /// for square caps the half-width's diagonal, which a cap corner
    /// reaches at any angle.
    fn reach(&self) -> f32 {
        let half = self.width.abs() * 0.5;
        match self.cap() {
            Some(LineCap::Square) | None => half * std::f32::consts::SQRT_2,
            Some(LineCap::Butt | LineCap::Round) => half,
        }
    }
}

impl Footprint for LineRec {
    fn local_bounds(&self) -> [f32; 4] {
        let ends = ordered(self.ab);
        if pixel_fixed(self.flags) {
            ends
        } else {
            grown(ends, self.reach())
        }
    }

    fn device_pad(&self) -> f32 {
        if pixel_fixed(self.flags) {
            AA_PAD_PX + self.reach()
        } else {
            AA_PAD_PX
        }
    }
}

macro_rules! rect_footprint {
    ($($ty:ty),*) => {$(
        impl Footprint for $ty {
            fn local_bounds(&self) -> [f32; 4] {
                ordered(self.rect)
            }

            fn device_pad(&self) -> f32 {
                AA_PAD_PX
            }
        }
    )*};
}

rect_footprint!(SpriteRec, ImageRec, EffectRec);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Paint, SlotRef};

    #[test]
    fn quads_cover_their_rect_and_shadows_their_reach() {
        let quad = QuadRec::new([10.0, 20.0, 0.0, 5.0], Paint::slot(1), 0)
            .with_border(Paint::slot(2), 4.0);
        assert_eq!(
            quad.local_bounds(),
            [0.0, 5.0, 10.0, 20.0],
            "border is inset"
        );
        assert_eq!(quad.device_pad(), AA_PAD_PX);
        let shadow = QuadRec::shadow([0.0, 0.0, 10.0, 10.0], Paint::slot(1), 2.0, 1.0, 0);
        assert_eq!(shadow.local_bounds(), [-7.0, -7.0, 17.0, 17.0]);
        let fixed = shadow.with_common_flags(flags::PIXEL_FIXED);
        assert_eq!(fixed.local_bounds(), [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(fixed.device_pad(), AA_PAD_PX + 7.0);
        let inset = QuadRec::shadow([0.0, 0.0, 10.0, 10.0], Paint::slot(1), 1.0, -8.0, 0);
        assert_eq!(
            inset.local_bounds(),
            [0.0, 0.0, 10.0, 10.0],
            "never shrinks"
        );
    }

    #[test]
    fn lines_cover_their_stroke_and_caps() {
        let line = LineRec::new([0.0, 10.0], [100.0, 10.0], 4.0, Paint::slot(1), 0);
        assert_eq!(line.local_bounds(), [-2.0, 8.0, 102.0, 12.0]);
        let square = line.with_cap(LineCap::Square).local_bounds();
        let reach = 2.0 * std::f32::consts::SQRT_2;
        assert_eq!(square, [-reach, 10.0 - reach, 100.0 + reach, 10.0 + reach]);
        let hairline = line.with_common_flags(flags::PIXEL_FIXED);
        assert_eq!(hairline.local_bounds(), [0.0, 10.0, 100.0, 10.0]);
        assert_eq!(hairline.device_pad(), AA_PAD_PX + 2.0);
    }

    #[test]
    fn rect_kinds_cover_their_rect() {
        let slot = SlotRef::new(1, 1).expect("fits");
        let sprite = SpriteRec::new([4.0, 4.0, 0.0, 0.0], slot, Paint::slot(1), 0);
        assert_eq!(sprite.local_bounds(), [0.0, 0.0, 4.0, 4.0]);
        let image = ImageRec::new([0.0, 0.0, 2.0, 3.0], [0.0; 4], slot, Paint::slot(1), 0);
        assert_eq!(
            (image.local_bounds(), image.device_pad()),
            ([0.0, 0.0, 2.0, 3.0], AA_PAD_PX)
        );
        let effect = EffectRec::new([1.0, 1.0, 2.0, 2.0], 0, 0, 0);
        assert_eq!(effect.local_bounds(), [1.0, 1.0, 2.0, 2.0]);
    }
}
