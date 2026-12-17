//! What a record covers: its local bounds and a device-pixel pad, so a
//! run's footprint is computed while paint writes it and the drawing
//! thread never scans records.

use crate::delta::Run;
use crate::emitter::{EmitterKind, EmitterRec, EmitterShape};
use crate::f16;
use crate::flags;
use crate::line::{LineCap, LineRec};
use crate::quad::{QuadRec, QuadVariant};
use crate::record::Record;
use crate::reserved::{EffectRec, GlyphRec, ImageRec, SeriesDrawRec, SpriteRec};

/// The anti-aliasing fringe every record may touch past its edge, in
/// device pixels.
pub const AA_PAD_PX: f32 = 1.0;

/// How far snapping can move an edge or a line's centre, in device pixels.
pub const SNAP_PAD_PX: f32 = 0.5;

mod sealed {
    pub trait Sealed {}
}

/// A record kind whose records do not carry their extent.
///
/// Paint gives such a run's bounds with
/// [`crate::SegmentRecorder::push_with_bounds`]: glyphs (the extent is the atlas slot's) and series draws (the range's).
/// Sealed: every other kind is [`Footprint`].
pub trait GivenBounds: Record + sealed::Sealed {}

impl sealed::Sealed for GlyphRec {}
impl GivenBounds for GlyphRec {}
impl sealed::Sealed for SeriesDrawRec {}
impl GivenBounds for SeriesDrawRec {}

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
    /// pixels: the anti-aliasing fringe, half a pixel when it snaps, and
    /// any pixel-fixed extent.
    fn device_pad(&self) -> f32;

    /// The [`Run`] flags this record allows its run, given its
    /// [`Footprint::local_bounds`] (which the recorder has computed): a run
    /// keeps the bits every record of it has. None, unless the kind says
    /// otherwise.
    #[inline]
    fn run_flags(&self, bounds: [f32; 4]) -> u8 {
        let _ = bounds;
        0
    }
}

/// A run's footprint as [`crate::SegmentRecorder::push`] computes it for
/// records of one row: the union of their local bounds, the largest device
/// pad, and the [`Run`] flags all of them allow.
///
/// A caller that pushes the same records again (a FULL replay of stored
/// records) keeps the run the recorder finished and hands it to
/// [`crate::SegmentRecorder::push_finished`], which does no work over
/// each record; in debug builds it checks the run's footprint against
/// this one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunFootprint {
    /// The union of the records' [`Footprint::local_bounds`].
    pub bounds: [f32; 4],
    /// The largest of their [`Footprint::device_pad`].
    pub pad: f32,
    /// The [`Run`] flags every record allows.
    pub flags: u8,
}

impl RunFootprint {
    /// `records`' footprint as one run, the one
    /// [`crate::SegmentRecorder::push`] gives them, when they all name one
    /// row. None when they name more than one row, or there are none.
    ///
    /// ```
    /// # use kui_records::*;
    /// let row = RowIndex::new(2).unwrap();
    /// let quad = |x0| QuadRec::new([x0, 0.0, 10.0, 10.0], Paint::slot(1), row);
    /// let footprint = RunFootprint::of(&[quad(0.0), quad(-4.0)]).unwrap();
    /// assert_eq!(footprint.bounds, [-4.0, 0.0, 10.0, 10.0]);
    /// assert_eq!(footprint.pad, AA_PAD_PX);
    /// let other = QuadRec::new([0.0; 4], Paint::slot(1), RowIndex::ZERO);
    /// assert_eq!(RunFootprint::of(&[quad(0.0), other]), None);
    /// ```
    #[must_use]
    pub fn of<R: Footprint>(records: &[R]) -> Option<Self> {
        let (first, rest) = records.split_first()?;
        let row = first.row();
        let mut bounds = first.local_bounds();
        let mut pad = first.device_pad();
        let mut flags = first.run_flags(bounds);
        for record in rest {
            if record.row() != row {
                return None;
            }
            let local = record.local_bounds();
            bounds = union(bounds, local);
            pad = pad.max(record.device_pad());
            flags &= record.run_flags(local);
        }
        Some(Self { bounds, pad, flags })
    }

    /// Its bits, so NaN and -0 compare as they are stored.
    pub(crate) fn bits(self) -> ([u32; 4], u32, u8) {
        (
            self.bounds.map(f32::to_bits),
            self.pad.to_bits(),
            self.flags,
        )
    }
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

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
pub(crate) use neon::Fold;
#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
pub(crate) use scalar::Fold;

/// A run's footprint while its records are folded in: the union of their
/// local boxes ([`union`]) and the largest of their pads, joined in record
/// order, each record's after the running one, as [`RunFootprint::of`]
/// joins them. The recorder's pushes fold through it.
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "neon"))))]
mod scalar {
    use super::union;

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct Fold {
        bounds: [f32; 4],
        pad: f32,
    }

    impl Fold {
        /// The first record's local box and pad.
        #[inline]
        pub(crate) const fn new(bounds: [f32; 4], pad: f32) -> Self {
            Self { bounds, pad }
        }

        /// Join the next record's.
        #[inline]
        pub(crate) fn add(&mut self, bounds: [f32; 4], pad: f32) {
            self.bounds = union(self.bounds, bounds);
            self.pad = self.pad.max(pad);
        }

        /// The union and the largest pad.
        #[inline]
        pub(crate) const fn finish(self) -> ([f32; 4], f32) {
            (self.bounds, self.pad)
        }
    }
}

/// [`scalar::Fold`] in NEON lane pairs: x0 y0 joined by `fminnm`, x1 y1 by
/// `fmaxnm`, and the pad by `fmaxnm`, the instructions LLVM lowers
/// `f32::min` and `f32::max` to on aarch64. That lowering first quiets each
/// operand the compiler cannot prove quiet (`fminnm v, v, v`), and a
/// running union or pad carried round a loop is one, so each join paid two
/// instructions more. Every operand here is quiet: a local box comes out
/// of `fminnm`, `fmaxnm`, an add or a subtract, a pad out of constants or
/// an add (every [`super::Footprint`] kind is this crate's), and on quiet
/// operands the instructions give the bits that lowering gives: a NaN
/// loses to a number, two NaNs give the running one, and -0 is below +0.
/// The tests check the two folds alike bit for bit, and the recorder's
/// push of every kind against [`super::RunFootprint::of`] with signaling NaNs in
/// its records (`delta::tests`).
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[allow(unsafe_code)] // NEON intrinsics; the crate root denies unsafe_code.
mod neon {
    use core::arch::aarch64::{
        float32x2_t, vdup_n_f32, vget_lane_f32, vmaxnm_f32, vminnm_f32, vset_lane_f32,
    };

    // SAFETY (every block below): the intrinsics need NEON, and this module
    // is built only for targets that have it (`target_feature = "neon"`).
    // None of them reads or writes memory.

    #[inline]
    fn pair(a: f32, b: f32) -> float32x2_t {
        // SAFETY: as above.
        unsafe { vset_lane_f32::<1>(b, vdup_n_f32(a)) }
    }

    #[inline]
    fn both(a: f32) -> float32x2_t {
        // SAFETY: as above.
        unsafe { vdup_n_f32(a) }
    }

    #[inline]
    fn lanes(v: float32x2_t) -> [f32; 2] {
        // SAFETY: as above.
        unsafe { [vget_lane_f32::<0>(v), vget_lane_f32::<1>(v)] }
    }

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct Fold {
        /// x0, y0.
        low: float32x2_t,
        /// x1, y1.
        high: float32x2_t,
        /// The pad, in both lanes.
        pad: float32x2_t,
    }

    impl Fold {
        /// The first record's local box and pad.
        #[inline]
        pub(crate) fn new([x0, y0, x1, y1]: [f32; 4], pad: f32) -> Self {
            Self {
                low: pair(x0, y0),
                high: pair(x1, y1),
                pad: both(pad),
            }
        }

        /// Join the next record's.
        #[inline]
        pub(crate) fn add(&mut self, [x0, y0, x1, y1]: [f32; 4], pad: f32) {
            // SAFETY: as above.
            unsafe {
                self.low = vminnm_f32(self.low, pair(x0, y0));
                self.high = vmaxnm_f32(self.high, pair(x1, y1));
                self.pad = vmaxnm_f32(self.pad, both(pad));
            }
        }

        /// The union and the largest pad.
        #[inline]
        pub(crate) fn finish(self) -> ([f32; 4], f32) {
            let ([x0, y0], [x1, y1]) = (lanes(self.low), lanes(self.high));
            ([x0, y0, x1, y1], lanes(self.pad)[0])
        }
    }
}

fn pixel_fixed(flags_word: u32) -> bool {
    flags_word & flags::PIXEL_FIXED != 0
}

/// The pad every record has: the anti-aliasing fringe, plus the half pixel
/// a snapped edge can move. A snapped quad under a pixel across keeps the
/// pixel its centre lies in, which reaches under 1 px past its rect; that
/// pixel's edges are whole, so no fringe lies past them, and 1.5 px holds it.
fn base_pad(flags_word: u32) -> f32 {
    if flags_word & flags::SNAP != 0 {
        AA_PAD_PX + SNAP_PAD_PX
    } else {
        AA_PAD_PX
    }
}

impl QuadRec {
    /// How far a shadow reaches past its rect: the spread plus three
    /// sigma, where the Gaussian has fallen below 1/256 of its peak. 0 for
    /// a plain rect (whose border is inset) and for an inset shadow (which
    /// is clipped strictly inside its rect).
    fn reach(&self) -> f32 {
        match self.variant() {
            Some(QuadVariant::Shadow) => {
                let (sigma, spread) = f16::unpack2(self.aux);
                (spread + 3.0 * sigma.abs()).max(0.0)
            }
            Some(QuadVariant::Rect | QuadVariant::InsetShadow) | None => 0.0,
        }
    }
}

impl Footprint for QuadRec {
    // Inlined into the recorder's pushes, the first record's included.
    #[inline]
    fn local_bounds(&self) -> [f32; 4] {
        let rect = ordered(self.rect);
        if pixel_fixed(self.flags) {
            rect
        } else {
            grown(rect, self.reach())
        }
    }

    /// A pixel-fixed shadow's spread and blur grow its box along its row's
    /// axes, which a turned row turns: a corner then reaches up to the
    /// square root of 2 times as far along the device's axes.
    fn device_pad(&self) -> f32 {
        if pixel_fixed(self.flags) {
            base_pad(self.flags) + self.reach() * std::f32::consts::SQRT_2
        } else {
            base_pad(self.flags)
        }
    }

    /// [`Run::SLIM`] for a quad drawn slim: a rect with no gradient, or an
    /// outer shadow ([`flags::QUAD_FULL`] clear). [`Run::NO_INSET`] for a
    /// quad that is no inset shadow (the variant's high bit clear).
    /// [`Run::SNAPPED_PLAIN`] for a snapped rect (variant 0) whose radii are
    /// all zero bits, with [`Run::WIDE`] when its rect spans
    /// [`Run::WIDE_SPAN`] on each axis: such a quad reaches nothing past
    /// its rect, so its bounds are its ordered rect, which the recorder has
    /// in hand.
    #[inline]
    fn run_flags(&self, [x0, y0, x1, y1]: [f32; 4]) -> u8 {
        // The variant's high bit is an inset shadow's (or the reserved
        // variant's, which draws nothing). The gradient bit is a rect's
        // alone: the setters leave a shadow without it, and a record that
        // sets it anyway draws full, which draws every quad.
        const _: () = assert!(
            flags::QUAD_FULL & flags::QUAD_VARIANT_MASK
                == (QuadVariant::InsetShadow as u32) << flags::QUAD_VARIANT_SHIFT,
            "the full variant bit is an inset shadow's"
        );
        // Every full bit sits in the class table's reach: none below the
        // variant field, where the shift below would drop it.
        const _: () = assert!(
            flags::QUAD_FULL & ((1 << flags::QUAD_VARIANT_SHIFT) - 1) == 0,
            "no full bit below the variant field"
        );
        // The full bits a rect can carry: its variant field is 0, so these
        // are all of `QUAD_FULL` it can have set (today the gradient bit).
        const RECT_FULL: u32 = flags::QUAD_FULL & !flags::QUAD_VARIANT_MASK;
        // The class of a quad that is not a snapped plain rect, by the
        // variant's high bit (bit 0 of the index) and the gradient bit
        // (bit 2): a load in place of the slim bit's test, so the inset
        // bit costs no instruction.
        const CLASS_SHIFT: u32 = flags::QUAD_VARIANT_SHIFT + 1;
        const _: () = assert!(
            (flags::QUAD_FULL >> CLASS_SHIFT) == 0b101
                && flags::QUAD_GRADIENT >> CLASS_SHIFT == 0b100,
            "the class index is the variant's high bit and the gradient bit"
        );
        const CLASS: [u8; 6] = [Run::SLIM | Run::NO_INSET, 0, 0, 0, Run::NO_INSET, 0];
        let wide = || x1 - x0 >= Run::WIDE_SPAN && y1 - y0 >= Run::WIDE_SPAN;
        // Not a snapped plain rect (rounded, or a shadow): one test, then the
        // class, and no float work.
        if self.flags & (flags::SNAP | flags::QUAD_VARIANT_MASK) != flags::SNAP
            || self.radii != [0, 0]
        {
            return CLASS[((self.flags >> CLASS_SHIFT) & 0b101) as usize];
        }
        // A snapped plain rect is slim unless it has a full bit. Tested as a
        // return of its own, the flat one (a chart's bar, a table's cell)
        // takes the slim bit as a constant: the slim bit's test made before
        // the plain one cost every such record about one instruction
        // (core/paint_full, +1.39 %), and so does a slim bit computed here
        // and ORed in (+1.5 %).
        if self.flags & RECT_FULL != 0 {
            // A square gradient strip: plain, and full.
            return Run::SNAPPED_PLAIN | Run::NO_INSET | (u8::from(wide()) * Run::WIDE);
        }
        Run::SNAPPED_PLAIN | Run::SLIM | Run::NO_INSET | (u8::from(wide()) * Run::WIDE)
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
            base_pad(self.flags) + self.reach()
        } else {
            base_pad(self.flags)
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
                base_pad(self.flags)
            }
        }
    )*};
}

rect_footprint!(SpriteRec, ImageRec, EffectRec);

impl EmitterRec {
    /// Conservative local reach around `anchor` over the emitter's lifetime.
    fn reach(&self) -> f32 {
        match self.kind() {
            Some(EmitterKind::Ring) => {
                let r = self.p0[0].abs().max(self.p0[1].abs());
                let half_w = self.p0[2].abs().max(self.p0[3].abs()) * 0.5;
                r + half_w
            }
            Some(EmitterKind::Burst) => {
                let t = if self.is_looping() {
                    self.ambient_period_s()
                } else {
                    f32::from(self.life_ms()) * 0.001
                };
                let speed = self.p0[0].abs().max(self.p0[1].abs());
                let gravity = self.p1[0].abs();
                let drag = self.p1[1].max(0.0);
                let travel = if drag > 1.0e-4 {
                    (1.0 - (-drag * t).exp()) / drag
                } else {
                    t
                };
                let size_max = self.p1[2].abs().max(self.p1[3].abs());
                let particle_reach = match self.shape() {
                    EmitterShape::Disc => size_max * 0.5,
                    // Spark capsule extends up to half_len <= 5.0 * radius
                    // plus half_thick <= 0.45 * radius (radius = size / 2).
                    EmitterShape::Spark => size_max * 2.75,
                };
                speed * travel + 0.5 * gravity * t * t + particle_reach
            }
            None => 0.0,
        }
    }
}

impl Footprint for EmitterRec {
    fn local_bounds(&self) -> [f32; 4] {
        let [ax, ay] = self.anchor;
        let reach = self.reach();
        [ax - reach, ay - reach, ax + reach, ay + reach]
    }

    fn device_pad(&self) -> f32 {
        match (self.kind(), self.shape()) {
            (Some(EmitterKind::Burst), EmitterShape::Spark) => base_pad(self.flags) + 0.5,
            _ => base_pad(self.flags),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Paint, RowIndex, SlotRef};

    const R0: RowIndex = RowIndex::ZERO;

    #[test]
    fn quads_cover_their_rect_and_shadows_their_reach() {
        let quad = QuadRec::new([10.0, 20.0, 0.0, 5.0], Paint::slot(1), R0)
            .with_border(Paint::slot(2), 4.0);
        assert_eq!(
            quad.local_bounds(),
            [0.0, 5.0, 10.0, 20.0],
            "border is inset"
        );
        assert_eq!(quad.device_pad(), AA_PAD_PX);
        let shadow = QuadRec::shadow([0.0, 0.0, 10.0, 10.0], Paint::slot(1), 2.0, 1.0, R0);
        assert_eq!(shadow.local_bounds(), [-7.0, -7.0, 17.0, 17.0]);
        let fixed = shadow.with_common_flags(flags::PIXEL_FIXED);
        assert_eq!(fixed.local_bounds(), [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(
            fixed.device_pad(),
            AA_PAD_PX + 7.0 * std::f32::consts::SQRT_2,
            "a turned row's corner"
        );
        let inset = QuadRec::shadow([0.0, 0.0, 10.0, 10.0], Paint::slot(1), 1.0, -8.0, R0);
        assert_eq!(
            inset.local_bounds(),
            [0.0, 0.0, 10.0, 10.0],
            "never shrinks"
        );
        let inner = QuadRec::inset_shadow(
            [2.0, 4.0, 20.0, 16.0],
            Paint::slot(1),
            [5.0, 6.0],
            8.0,
            2.0,
            R0,
        );
        assert_eq!(
            inner.local_bounds(),
            [2.0, 4.0, 20.0, 16.0],
            "inset shadow stays strictly inside its rect"
        );
        assert_eq!(inner.device_pad(), AA_PAD_PX);
        assert_eq!(
            inner.with_common_flags(flags::PIXEL_FIXED).device_pad(),
            AA_PAD_PX,
            "pixel-fixed inset shadow never grows outside its rect"
        );
    }

    #[test]
    fn lines_cover_their_stroke_and_caps() {
        let line = LineRec::new([0.0, 10.0], [100.0, 10.0], 4.0, Paint::slot(1), R0);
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
        let sprite = SpriteRec::new([4.0, 4.0, 0.0, 0.0], slot, Paint::slot(1), R0);
        assert_eq!(sprite.local_bounds(), [0.0, 0.0, 4.0, 4.0]);
        let image = ImageRec::new([0.0, 0.0, 2.0, 3.0], [0.0; 4], slot, Paint::slot(1), R0);
        assert_eq!(
            (image.local_bounds(), image.device_pad()),
            ([0.0, 0.0, 2.0, 3.0], AA_PAD_PX)
        );
        let effect = EffectRec::new([1.0, 1.0, 2.0, 2.0], 0, 0, R0);
        assert_eq!(effect.local_bounds(), [1.0, 1.0, 2.0, 2.0]);
    }

    #[test]
    fn a_snapped_record_pads_the_half_pixel_its_edge_can_move() {
        // A quad whose left edge sits on a half pixel: snapping moves the
        // edge to a whole pixel, half a pixel out, and the fringe lies
        // 1 px past that.
        let quad = QuadRec::new([10.5, 10.5, 20.5, 20.5], Paint::slot(1), R0)
            .with_common_flags(flags::SNAP);
        let pad = quad.device_pad();
        assert_eq!(pad, AA_PAD_PX + SNAP_PAD_PX);
        let drawn_left = 10.5_f32.round_ties_even() - AA_PAD_PX;
        assert!(drawn_left >= quad.local_bounds()[0] - pad);
        assert!(
            drawn_left < quad.local_bounds()[0] - AA_PAD_PX,
            "the fringe alone would miss the moved edge"
        );
        let line = LineRec::new([0.0, 3.5], [8.0, 3.5], 1.0, Paint::slot(1), R0)
            .with_common_flags(flags::SNAP | flags::PIXEL_FIXED);
        assert_eq!(line.device_pad(), AA_PAD_PX + SNAP_PAD_PX + 0.5);
        let slot = SlotRef::new(1, 1).expect("fits");
        let sprite =
            SpriteRec::new([0.5; 4], slot, Paint::slot(1), R0).with_common_flags(flags::SNAP);
        assert_eq!(sprite.device_pad(), AA_PAD_PX + SNAP_PAD_PX);
    }

    fn flags_of<R: Footprint>(record: &R) -> u8 {
        record.run_flags(record.local_bounds())
    }

    #[test]
    fn only_snapped_plain_quads_allow_run_flags() {
        // Every quad but an inset shadow has no inset.
        let slim = Run::SLIM | Run::NO_INSET;
        let both = Run::SNAPPED_PLAIN | Run::WIDE | Run::NO_INSET;
        let quad = |rect| QuadRec::new(rect, Paint::slot(1), R0);
        let snapped = |rect| quad(rect).with_common_flags(flags::SNAP);
        // Corners in either order; a border is inset, so it is plain.
        assert_eq!(flags_of(&snapped([10.0, 10.0, 0.0, 0.0])), both | slim);
        let bordered = snapped([0.0, 0.0, 10.0, 10.0]).with_border(Paint::slot(2), 3.0);
        assert_eq!(flags_of(&bordered), both | slim);
        // Square snapped gradient strips stay on the exact-run path, but
        // only the full pipeline draws a gradient.
        let grad_strip = snapped([0.0, 0.0, 10.0, 10.0]).with_gradient(Paint::slot(2), 180.0);
        assert_eq!(flags_of(&grad_strip), both);
        assert_eq!(
            flags_of(&bordered.with_common_flags(flags::PIXEL_FIXED | flags::OPAQUE)),
            both | slim
        );
        // Under two units on an axis: plain, not wide.
        for rect in [
            [0.0, 0.0, 10.0, 1.9],
            [0.0, 0.0, 1.0, 10.0],
            [0.0, 0.0, f32::NAN, 10.0],
        ] {
            assert_eq!(flags_of(&snapped(rect)), Run::SNAPPED_PLAIN | slim);
        }
        // Not snapped, rounded, or a shadow (outer or inset): not plain.
        // All but the inset shadow and a gradient are slim; only the inset
        // shadow has an inset.
        assert_eq!(flags_of(&quad([0.0, 0.0, 10.0, 10.0])), slim);
        assert_eq!(
            flags_of(&snapped([0.0, 0.0, 10.0, 10.0]).with_radii([0.0, 0.0, 0.5, 0.0])),
            slim
        );
        let rounded_grad = quad([0.0, 0.0, 10.0, 10.0])
            .with_radii([2.0; 4])
            .with_gradient(Paint::slot(2), 90.0);
        assert_eq!(flags_of(&rounded_grad), Run::NO_INSET);
        let shadow = QuadRec::shadow([0.0, 0.0, 10.0, 10.0], Paint::slot(1), 0.0, 0.0, R0)
            .with_common_flags(flags::SNAP);
        assert_eq!(flags_of(&shadow), slim);
        let inset_shadow = QuadRec::inset_shadow(
            [0.0, 0.0, 10.0, 10.0],
            Paint::slot(1),
            [0.0, 1.0],
            0.0,
            0.0,
            R0,
        )
        .with_common_flags(flags::SNAP);
        assert_eq!(flags_of(&inset_shadow), 0);
        // The reserved variant 3 (which draws nothing) is counted an inset:
        // its run draws with the inset strip, which draws it as nothing too.
        let mut reserved = quad([0.0, 0.0, 10.0, 10.0]);
        reserved.flags |= flags::QUAD_VARIANT_MASK;
        assert_eq!(flags_of(&reserved), 0);
        let mut graded = inset_shadow;
        graded.flags |= flags::QUAD_GRADIENT;
        assert_eq!(
            flags_of(&graded),
            0,
            "a gradient bit on an inset shadow keeps it an inset"
        );
        let line = LineRec::new([0.0, 3.0], [8.0, 3.0], 4.0, Paint::slot(1), R0)
            .with_common_flags(flags::SNAP);
        assert_eq!(flags_of(&line), 0);
    }

    /// [`QuadRec::run_flags`], which tests the plain class before the slim
    /// bit and reads the class from a table, classifies as the slim-first
    /// formula it replaced (with the inset bit by its own test): every
    /// combination of the flag bits a quad uses (all of `QUAD_FULL` among
    /// them), three gradient angles, zero and non-zero radii (-0 among
    /// them), on wide, thin, unordered, empty and NaN rects, with the bounds
    /// the recorder passes and with the raw rect. A plain-first formula that
    /// takes every snapped plain rect as slim (planted) is told apart.
    #[test]
    fn run_flags_match_the_slim_first_formula() {
        fn class(quad: &QuadRec) -> u8 {
            let inset = quad.flags & (2 << flags::QUAD_VARIANT_SHIFT) != 0;
            (u8::from(quad.flags & flags::QUAD_FULL == 0) * Run::SLIM)
                | (u8::from(!inset) * Run::NO_INSET)
        }
        fn slim_first(quad: &QuadRec, [x0, y0, x1, y1]: [f32; 4]) -> u8 {
            let slim = class(quad);
            if quad.flags & (flags::SNAP | flags::QUAD_VARIANT_MASK) != flags::SNAP
                || quad.radii != [0, 0]
            {
                return slim;
            }
            let wide = x1 - x0 >= Run::WIDE_SPAN && y1 - y0 >= Run::WIDE_SPAN;
            Run::SNAPPED_PLAIN | (u8::from(wide) * Run::WIDE) | slim
        }
        fn planted(quad: &QuadRec, [x0, y0, x1, y1]: [f32; 4]) -> u8 {
            if quad.flags & (flags::SNAP | flags::QUAD_VARIANT_MASK) == flags::SNAP
                && quad.radii == [0, 0]
            {
                let wide = x1 - x0 >= Run::WIDE_SPAN && y1 - y0 >= Run::WIDE_SPAN;
                return Run::SNAPPED_PLAIN
                    | Run::SLIM
                    | Run::NO_INSET
                    | (u8::from(wide) * Run::WIDE);
            }
            class(quad)
        }
        let bits = [
            flags::SNAP,
            flags::PIXEL_FIXED,
            flags::LIT0,
            flags::LIT1,
            flags::OPAQUE,
            1 << flags::QUAD_VARIANT_SHIFT,
            2 << flags::QUAD_VARIANT_SHIFT,
            flags::QUAD_AUX_LITERAL,
            flags::QUAD_GRADIENT,
            flags::QUAD_INSET_MIRROR,
        ];
        let all = bits.iter().fold(0, |word, &bit| word | bit);
        assert_eq!(
            all & flags::QUAD_FULL,
            flags::QUAD_FULL,
            "every full bit is tried"
        );
        let angles = [
            0,
            1 << flags::QUAD_GRADIENT_ANGLE_SHIFT,
            flags::QUAD_GRADIENT_ANGLE_MASK,
        ];
        let radii_set = [[0, 0], [1, 0], [0, 1 << 16], [0x8000, 0]];
        let rects = [
            [0.0, 0.0, 10.0, 10.0],
            [10.0, 10.0, 0.0, 0.0],
            [0.0, 0.0, 10.0, 1.9],
            [0.0, 0.0, 1.0, 10.0],
            [0.0, 0.0, 2.0, 2.0],
            [0.0; 4],
            [0.0, 0.0, f32::NAN, 10.0],
        ];
        let (mut cases, mut planted_apart) = (0, 0);
        for set in 0_u32..1 << bits.len() {
            let word = bits
                .iter()
                .enumerate()
                .filter(|&(i, _)| set & (1 << i) != 0)
                .fold(0, |word, (_, &bit)| word | bit);
            for angle in angles {
                for radii in radii_set {
                    for rect in rects {
                        let mut quad = QuadRec::new(rect, Paint::slot(1), R0);
                        quad.flags = word | angle;
                        quad.radii = radii;
                        for bounds in [quad.local_bounds(), rect] {
                            let want = slim_first(&quad, bounds);
                            assert_eq!(
                                quad.run_flags(bounds),
                                want,
                                "flags {:#x}, radii {radii:?}, bounds {bounds:?}",
                                quad.flags
                            );
                            planted_apart += usize::from(planted(&quad, bounds) != want);
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 1024 * 3 * 4 * 7 * 2);
        assert!(planted_apart > 0, "the planted formula is told apart");
    }

    #[test]
    fn emitter_spark_reach_covers_capsule_elongation() {
        use crate::{BurstSpec, EmitterBlend, EmitterCurve};
        let make = |shape| {
            EmitterRec::burst(BurstSpec {
                anchor: [50.0, 50.0],
                count: 8,
                speed: [10.0, 10.0],
                cone: [0.0, 1.0],
                gravity: 0.0,
                drag: 0.0,
                size: [8.0, 4.0],
                fade: EmitterCurve::Linear,
                seed: 1,
                palette_slot: 1,
                blend: EmitterBlend::Over,
                shape,
                start_ns: 0,
                life_ms: 100,
                row: R0,
            })
        };
        let disc = make(EmitterShape::Disc);
        let spark = make(EmitterShape::Spark);
        // travel = 10 * 0.1 = 1.0; disc adds 8 * 0.5 = 4.0 (reach 5.0);
        // spark adds 8 * 2.75 = 22.0 (reach 23.0), plus 0.5 px min half-thick pad.
        assert_eq!(disc.local_bounds(), [45.0, 45.0, 55.0, 55.0]);
        assert_eq!(spark.local_bounds(), [27.0, 27.0, 73.0, 73.0]);
        assert_eq!(disc.device_pad(), AA_PAD_PX);
        assert_eq!(spark.device_pad(), AA_PAD_PX + 0.5);
    }

    /// The quiet values a fold sees, by their bits: zeros of both signs,
    /// numbers, infinities, the smallest subnormal, and NaNs of both signs
    /// with distinct payloads (two NaNs give the running one, so the
    /// payloads tell the operands apart).
    const QUIET: [u32; 16] = [
        0x0000_0000,
        0x8000_0000,
        0x3f80_0000,
        0xbf80_0000,
        0x3fc0_0000,
        0x4050_0000,
        0x7f80_0000,
        0xff80_0000,
        0x7f7f_ffff,
        0xff7f_ffff,
        0x0000_0001,
        0x0080_0000,
        0x7fc0_0000,
        0xffc0_0000,
        0x7fc0_0123,
        0xffc0_0456,
    ];

    /// [`Fold`] (NEON lane pairs on aarch64) folds every three quiet values
    /// in every lane, the pad's included, to the bits the scalar fold (the
    /// one every other target builds) gives.
    #[test]
    fn the_fold_joins_as_the_scalar_fold_does() {
        let value = |at: usize| f32::from_bits(QUIET[at]);
        let mut folds = 0;
        for a in 0..QUIET.len() {
            for b in 0..QUIET.len() {
                for c in 0..QUIET.len() {
                    let records = [
                        ([a, b, c, a].map(value), value(a)),
                        ([b, c, a, b].map(value), value(b)),
                        ([c, a, b, c].map(value), value(c)),
                    ];
                    let mut fold = Fold::new(records[0].0, records[0].1);
                    let mut scalar = scalar::Fold::new(records[0].0, records[0].1);
                    for (bounds, pad) in &records[1..] {
                        fold.add(*bounds, *pad);
                        scalar.add(*bounds, *pad);
                    }
                    let bits =
                        |(bounds, pad): ([f32; 4], f32)| (bounds.map(f32::to_bits), pad.to_bits());
                    assert_eq!(bits(fold.finish()), bits(scalar.finish()), "{records:?}");
                    folds += 1;
                }
            }
        }
        assert_eq!(folds, 4096);
    }

    /// The positive control: the scalar fold tells apart two NaNs joined in
    /// either order, a NaN against a number, and -0 against +0. Only on
    /// aarch64, where `f32::min` and `f32::max` lower to `fminnm` and
    /// `fmaxnm`: Rust leaves a tie of +0 and -0, and which of two NaNs
    /// comes back, to the target.
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    #[test]
    fn the_scalar_fold_sees_the_order_and_the_sign() {
        let fold = |first: u32, then: u32| {
            let mut fold = scalar::Fold::new([f32::from_bits(first); 4], 1.0);
            fold.add([f32::from_bits(then); 4], 1.0);
            fold.finish().0.map(f32::to_bits)
        };
        assert_ne!(
            fold(0x7fc0_0123, 0xffc0_0456),
            fold(0xffc0_0456, 0x7fc0_0123)
        );
        assert_eq!(fold(0x7fc0_0123, 0x3f80_0000), [0x3f80_0000; 4]);
        assert_eq!(
            fold(0x0000_0000, 0x8000_0000),
            [0x8000_0000, 0x8000_0000, 0x0000_0000, 0x0000_0000]
        );
    }

    /// The control for the recorder's sweep with signaling NaNs
    /// (`delta::tests`): a signaling NaN that reached the NEON fold as it
    /// came would give other bits than the scalar fold, which quiets it
    /// first, so the sweep would see it.
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    #[test]
    fn a_signaling_nan_folded_raw_is_told_apart() {
        let signaling = f32::from_bits(std::hint::black_box(0x7fa0_0000));
        let mut fold = Fold::new([1.5; 4], 1.0);
        let mut scalar = scalar::Fold::new([1.5; 4], 1.0);
        fold.add([signaling; 4], signaling);
        scalar.add([signaling; 4], signaling);
        let bits = |(bounds, pad): ([f32; 4], f32)| (bounds.map(f32::to_bits), pad.to_bits());
        assert_ne!(bits(fold.finish()), bits(scalar.finish()));
    }
}
