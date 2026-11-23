//! The subpixel rule a glyph's raster key and its draw share.

/// How many subpixel bins a device pixel holds along x (and along y): a
/// glyph is rastered at a quarter-pixel offset.
pub const SUBPIXEL_BINS: u32 = 4;

/// Split a device-pixel coordinate into the whole pixel a glyph is drawn
/// at and its subpixel bin (0 to 3, a quarter pixel each).
///
/// It is the rule that chose the bin in a glyph's raster key, so a draw
/// that re-derives a glyph's whole pixel from a coordinate must use it,
/// not `floor` or a plain round, or the glyph jitters by a pixel.
///
/// It is cosmic-text's `SubpixelBin::new` (cosmic-text 0.19.0
/// `src/glyph_cache.rs`): `x` rounds to the nearest quarter, half a
/// quarter away from zero, so a fraction of 0.875 and above carries into
/// the next pixel; a negative `x` mirrors it, so -0.125 is bin 3 of pixel
/// -1. In steps a shader can copy line for line:
///
/// ```text
/// a = abs(x) * 4.0                      // exact: a power of two
/// q = i32(floor(a))
/// if a - floor(a) >= 0.5 { q += 1 }     // exact: ties away from zero
/// if x < 0.0 { q = -q }
/// whole = q >> 2u                       // an arithmetic shift: floor(q / 4)
/// bin = q & 3
/// ```
///
/// Not `floor(4x + 0.5)`, whose addition rounds (a hair below 0.125 lands
/// in bin 1) and which moves -0.125 to bin 0; and not WGSL's `round`,
/// which takes ties to even. Every step is exact, so it agrees with
/// cosmic-text for every `|x|` below 2^29, far past any device
/// coordinate, and a compiler that fuses or contracts float steps cannot
/// change it. `-0.0` is pixel 0, bin 0; so is NaN here, where cosmic-text
/// gives pixel 1 or -1 (by the NaN's sign), bin 0.
///
/// A shader agrees with a glyph's key only when its `x` is the very float
/// the key was binned from: cosmic-text computes a glyph's position with
/// a fused multiply-add, so mirroring this rule on a recomputed
/// coordinate does not make it safe; carry the position the shape gave.
#[inline]
#[must_use]
pub fn subpixel_split(x: f32) -> (i32, u32) {
    let quarters = x.abs() * 4.0;
    let floor = quarters.floor();
    // `as` saturates; past 2^23 quarters every float is whole, so the
    // carry is 0 and the sum cannot overflow.
    let mut q = floor as i32 + i32::from(quarters - floor >= 0.5);
    if x < 0.0 {
        q = -q;
    }
    (q >> 2, (q & 3) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_quarter_s_middle_is_its_edge_and_ties_go_away_from_zero() {
        let cases = [
            (0.0, (0, 0)),
            (-0.0, (0, 0)),
            (0.124, (0, 0)),
            (0.125, (0, 1)),
            (0.374, (0, 1)),
            (0.375, (0, 2)),
            (0.625, (0, 3)),
            (0.874, (0, 3)),
            (0.875, (1, 0)),
            (1.3, (1, 1)),
            (-0.124, (0, 0)),
            (-0.125, (-1, 3)),
            (-0.375, (-1, 2)),
            (-0.625, (-1, 1)),
            (-0.875, (-1, 0)),
            (-1.3, (-2, 3)),
            // A hair either side of an edge, where `floor(4x + 0.5)`
            // rounds across it.
            (0.125_f32.next_down(), (0, 0)),
            (0.125_f32.next_up(), (0, 1)),
            (0.875_f32.next_down(), (0, 3)),
            ((-0.125_f32).next_up(), (0, 0)),
            ((-0.875_f32).next_up(), (-1, 1)),
            (1_048_576.0 + 0.125, (1_048_576, 1)),
            (f32::NAN, (0, 0)),
        ];
        for (x, want) in cases {
            assert_eq!(subpixel_split(x), want, "{x}");
        }
    }
}
