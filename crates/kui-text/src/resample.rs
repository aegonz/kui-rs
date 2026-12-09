//! Resampling RGBA images: straight-alpha sRGB8 in, straight-alpha sRGB8
//! out, four bytes a texel (R, G, B, A), rows top to bottom.
//!
//! It knows no glyph: the colour glyph path sizes emoji bitmaps with it,
//! and images can share it.
//!
//! - **In light, premultiplied.** Each texel is decoded from sRGB to linear
//!   light and multiplied by its alpha before any filtering, so a
//!   transparent texel (whose colour bytes may be black) adds no colour to
//!   its neighbours: a red edge stays red as it fades, never darker.
//! - **Down: an area filter.** Each output texel is the exact
//!   area-weighted mean of the source texels under it (separable: the
//!   weights are the overlap lengths along each axis).
//! - **Up: bilinear** between the four nearest texel centres, clamped at
//!   the edges.
//! - **Out:** un-premultiplied and encoded back to sRGB8; a texel of alpha
//!   0 is all zero. An axis that keeps its size is copied along that axis.
//!   An image that keeps both sizes is copied byte for byte, with no round
//!   trip through light.
//! - **A mirror** is taken of the output, row by row, so a mirrored
//!   resample is exactly the resample mirrored.
//! - **Warm, it allocates nothing:** a [`Resampler`] keeps its scratch, up
//!   to 65,536 texels (256 × 256) a buffer; a larger image's scratch is
//!   given back after it.

use std::cmp::Ordering;
use std::sync::OnceLock;

/// sRGB8 to linear light, by byte.
fn decode_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|byte| {
            let c = byte as f32 / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    })
}

/// The scratch a [`Resampler`] keeps between images, in texels a buffer
/// (16 bytes each): enough for a 256 × 256 image, past Apple Color
/// Emoji's largest strike (160 px).
pub(crate) const KEEP_TEXELS: usize = 256 * 256;

/// Steps of [`encode_table`] over linear light 0 to 1.
const ENCODE_STEPS: usize = 4096;

/// Linear light at `i / ENCODE_STEPS` to sRGB, scaled to 0-255 (not yet
/// rounded); read with linear interpolation between steps.
fn encode_table() -> &'static [f32; ENCODE_STEPS + 1] {
    static TABLE: OnceLock<[f32; ENCODE_STEPS + 1]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let l = i as f32 / ENCODE_STEPS as f32;
            let c = if l <= 0.003_130_8 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            };
            c * 255.0
        })
    })
}

/// Linear light `l` (clamped to 0-1) as an sRGB8 byte, through `table`
/// ([`encode_table`]).
fn encode(table: &[f32; ENCODE_STEPS + 1], l: f32) -> u8 {
    let at = l.clamp(0.0, 1.0) * ENCODE_STEPS as f32;
    let i = (at as usize).min(ENCODE_STEPS - 1);
    let (a, b) = (table[i], table[i + 1]);
    (a + (b - a) * (at - i as f32)).round() as u8
}

/// The source texels one output texel reads along an axis: from `first`,
/// `weights[from..to]` of [`Resampler::weights`].
#[derive(Clone, Copy, Debug, Default)]
struct Taps {
    first: u32,
    from: u32,
    to: u32,
}

/// Resamples RGBA images ([module docs](self)); its scratch stays warm.
#[derive(Debug, Default)]
pub struct Resampler {
    /// The source in premultiplied linear light.
    light: Vec<[f32; 4]>,
    /// After the horizontal pass.
    across: Vec<[f32; 4]>,
    /// After the vertical pass.
    done: Vec<[f32; 4]>,
    /// Each output column's and row's taps.
    columns: Vec<Taps>,
    rows: Vec<Taps>,
    /// The taps' weights.
    weights: Vec<f32>,
}

impl Resampler {
    /// A resampler with empty scratch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `src` (`from` = w × h texels), mirrored left to right when `flip`,
    /// resampled to `to` = w × h texels into `dst` (cleared first). Every
    /// size must be at least 1, `src` must hold w × h × 4 bytes and every
    /// buffer's size must fit in memory, or `dst` is left empty and
    /// `false` returned.
    #[must_use]
    pub fn resample(
        &mut self,
        src: &[u8],
        from: [u32; 2],
        flip: bool,
        to: [u32; 2],
        dst: &mut Vec<u8>,
    ) -> bool {
        dst.clear();
        let [sw, sh] = from.map(|v| v as usize);
        let [dw, dh] = to.map(|v| v as usize);
        // Every buffer's size, checked (its texels are 16 bytes at most): a
        // wrapped product would pass the length check against a short
        // `src`.
        let fits = [(sw, sh), (dw, sh), (dw, dh)].into_iter().all(|(w, h)| {
            w.checked_mul(h)
                .and_then(|texels| texels.checked_mul(size_of::<[f32; 4]>()))
                .is_some_and(|bytes| isize::try_from(bytes).is_ok())
        });
        if sw == 0 || sh == 0 || dw == 0 || dh == 0 || !fits || src.len() != sw * sh * 4 {
            return false;
        }
        if from == to {
            dst.reserve(src.len());
            for row in src.chunks_exact(sw * 4) {
                if flip {
                    for texel in row.chunks_exact(4).rev() {
                        dst.extend_from_slice(texel);
                    }
                } else {
                    dst.extend_from_slice(row);
                }
            }
            return true;
        }
        let decode = decode_table();
        self.light.clear();
        self.light.reserve(sw * sh);
        for t in src.chunks_exact(4) {
            let a = f32::from(t[3]) / 255.0;
            self.light.push([
                decode[usize::from(t[0])] * a,
                decode[usize::from(t[1])] * a,
                decode[usize::from(t[2])] * a,
                a,
            ]);
        }
        self.weights.clear();
        taps(sw, dw, &mut self.columns, &mut self.weights);
        taps(sh, dh, &mut self.rows, &mut self.weights);
        // Across: sh rows of dw texels.
        self.across.clear();
        self.across.resize(dw * sh, [0.0; 4]);
        for y in 0..sh {
            let line = &self.light[y * sw..(y + 1) * sw];
            for (x, column) in self.columns.iter().enumerate() {
                self.across[y * dw + x] = mix(line, 1, column, &self.weights);
            }
        }
        // Down: dh rows of dw texels.
        self.done.clear();
        self.done.resize(dw * dh, [0.0; 4]);
        for (y, row) in self.rows.iter().enumerate() {
            for x in 0..dw {
                let column = &self.across[x..];
                self.done[y * dw + x] = mix(column, dw, row, &self.weights);
            }
        }
        dst.reserve(dw * dh * 4);
        let table = encode_table();
        let byte = |l: f32| encode(table, l);
        for row in self.done.chunks_exact(dw) {
            let mut push = |&[r, g, b, a]: &[f32; 4]| {
                let a = a.clamp(0.0, 1.0);
                let alpha = (a * 255.0).round() as u8;
                if alpha == 0 {
                    dst.extend_from_slice(&[0; 4]);
                } else {
                    dst.extend_from_slice(&[byte(r / a), byte(g / a), byte(b / a), alpha]);
                }
            };
            if flip {
                row.iter().rev().for_each(&mut push);
            } else {
                row.iter().for_each(&mut push);
            }
        }
        self.trim();
        true
    }

    /// Give back the scratch an image past [`KEEP_TEXELS`] grew.
    fn trim(&mut self) {
        for texels in [&mut self.light, &mut self.across, &mut self.done] {
            if texels.capacity() > KEEP_TEXELS {
                texels.clear();
                texels.shrink_to(KEEP_TEXELS);
            }
        }
        for taps in [&mut self.columns, &mut self.rows] {
            if taps.capacity() > KEEP_TEXELS {
                taps.clear();
                taps.shrink_to(KEEP_TEXELS);
            }
        }
        if self.weights.capacity() > KEEP_TEXELS {
            self.weights.clear();
            self.weights.shrink_to(KEEP_TEXELS);
        }
    }
}

/// The taps of each of `to` output texels over `from` source texels along
/// one axis, into `out` (cleared) with their weights appended to
/// `weights`: the area filter down, bilinear up, one tap of weight 1 when
/// the size holds.
fn taps(from: usize, to: usize, out: &mut Vec<Taps>, weights: &mut Vec<f32>) {
    out.clear();
    let ratio = from as f64 / to as f64;
    for i in 0..to {
        let start = weights.len() as u32;
        let first = match to.cmp(&from) {
            Ordering::Equal => {
                weights.push(1.0);
                i
            }
            Ordering::Less => {
                // The output texel covers [lo, hi) of the source, `ratio`
                // long.
                let (lo, hi) = (i as f64 * ratio, (i + 1) as f64 * ratio);
                let first = lo.floor() as usize;
                let last = (hi.ceil() as usize).min(from);
                for j in first..last {
                    let overlap = hi.min((j + 1) as f64) - lo.max(j as f64);
                    weights.push((overlap / ratio) as f32);
                }
                first
            }
            Ordering::Greater => {
                // Bilinear between the texel centres either side of this
                // texel's centre, clamped to the edges.
                let at = ((i as f64 + 0.5) * ratio - 0.5).clamp(0.0, (from - 1) as f64);
                let first = (at.floor() as usize).min(from - 1);
                let frac = (at - first as f64) as f32;
                if first + 1 < from && frac > 0.0 {
                    weights.extend_from_slice(&[1.0 - frac, frac]);
                } else {
                    weights.push(1.0);
                }
                first
            }
        };
        out.push(Taps {
            first: first as u32,
            from: start,
            to: weights.len() as u32,
        });
    }
}

/// The weighted sum of `taps` over `line`, whose texels are `stride` apart.
fn mix(line: &[[f32; 4]], stride: usize, taps: &Taps, weights: &[f32]) -> [f32; 4] {
    let mut sum = [0.0; 4];
    let weights = &weights[taps.from as usize..taps.to as usize];
    for (k, &w) in weights.iter().enumerate() {
        let texel = line[(taps.first as usize + k) * stride];
        for c in 0..4 {
            sum[c] += texel[c] * w;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(texels: &[[u8; 4]]) -> Vec<u8> {
        texels.iter().flatten().copied().collect()
    }

    fn run(src: &[[u8; 4]], from: [u32; 2], flip: bool, to: [u32; 2]) -> Vec<[u8; 4]> {
        let mut out = Vec::new();
        assert!(Resampler::new().resample(&image(src), from, flip, to, &mut out));
        out.chunks_exact(4)
            .map(|t| [t[0], t[1], t[2], t[3]])
            .collect()
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const CLEAR: [u8; 4] = [0; 4];

    #[test]
    fn the_same_size_is_a_copy_and_a_flip_mirrors_each_row() {
        let src = [
            [1, 2, 3, 4],
            [5, 6, 7, 8],
            [9, 10, 11, 12],
            [13, 14, 15, 16],
        ];
        assert_eq!(run(&src, [2, 2], false, [2, 2]), src);
        assert_eq!(
            run(&src, [2, 2], true, [2, 2]),
            [src[1], src[0], src[3], src[2]]
        );
    }

    /// A red texel beside a transparent one (black colour bytes, as PNGs
    /// often store it) halves to red at half alpha: premultiplied, the
    /// transparent texel adds no black. Averaging the bytes would give
    /// (128, 0, 0) at half alpha, a darker red.
    #[test]
    fn a_red_edge_stays_red_as_it_fades() {
        let out = run(&[RED, CLEAR], [2, 1], false, [1, 1]);
        assert_eq!(out, [[255, 0, 0, 128]]);
        // And through a 4:3 area filter, every output texel stays red.
        let src = [RED, CLEAR, RED, CLEAR];
        for texel in run(&src, [4, 1], false, [3, 1]) {
            assert_eq!(texel[..3], [255, 0, 0], "{texel:?}");
        }
    }

    /// A transparent texel adds no colour whatever its colour bytes: red
    /// beside a transparent blue stays red. Beside an opaque blue, a half
    /// transparent red weighs half: in light, red 0.502 × 0.5 and blue
    /// 1 × 0.5 over alpha 0.751, so red 0.334 (sRGB 156) and blue 0.666
    /// (sRGB 213). Averaging colour without the alpha weights would give
    /// blue at full strength beside the clear texel, and red 0.666 (213)
    /// beside the opaque one.
    #[test]
    fn a_texel_s_colour_counts_by_its_alpha() {
        let clear_blue = [0, 0, 255, 0];
        assert_eq!(
            run(&[RED, clear_blue], [2, 1], false, [1, 1]),
            [[255, 0, 0, 128]]
        );
        let [[r, g, b, a]] = run(&[[255, 0, 0, 128], [0, 0, 255, 255]], [2, 1], false, [1, 1])[..]
        else {
            panic!("one texel");
        };
        assert!(
            r.abs_diff(156) <= 1 && g == 0 && b.abs_diff(213) <= 1,
            "{r} {g} {b}"
        );
        assert!(matches!(a, 191 | 192), "(128 + 255) / 2 = 191.5: {a}");
    }

    /// Black and white average in light: linear 0.5 is sRGB 188, not 128.
    #[test]
    fn opaque_texels_average_in_linear_light() {
        let out = run(
            &[[0, 0, 0, 255], [255, 255, 255, 255]],
            [2, 1],
            false,
            [1, 1],
        );
        assert_eq!(out, [[188, 188, 188, 255]]);
    }

    /// The area filter weighs each source texel by the part of it under the
    /// output texel: 3 to 2 gives the first output 2/3 of texel 0 and 1/3
    /// of texel 1 (alpha only, so no colour rounding hides the weights).
    #[test]
    fn the_area_filter_weighs_by_overlap() {
        let src = [[0, 0, 0, 255], [0, 0, 0, 0], [0, 0, 0, 255]];
        let out = run(&src, [3, 1], false, [2, 1]);
        let alpha = |a: f32| (a * 255.0).round() as u8;
        assert_eq!(out[0][3], alpha(2.0 / 3.0));
        assert_eq!(out[1][3], alpha(2.0 / 3.0));
        // Down both axes at once: a 4 × 4 checker of opaque and clear
        // texels to 2 × 2 is half alpha everywhere.
        let checker: Vec<[u8; 4]> = (0..16)
            .map(|i| if (i % 4 + i / 4) % 2 == 0 { RED } else { CLEAR })
            .collect();
        assert_eq!(run(&checker, [4, 4], false, [2, 2]), [[255, 0, 0, 128]; 4]);
    }

    /// Up, bilinear: a texel centre falls between two sources a quarter of
    /// the way along, and the edges clamp.
    #[test]
    fn upscaling_is_bilinear_and_clamped() {
        let src = [[0, 0, 0, 0], [0, 0, 0, 255]];
        let out = run(&src, [2, 1], false, [4, 1]);
        let alpha: Vec<u8> = out.iter().map(|t| t[3]).collect();
        assert_eq!(alpha, [0, 64, 191, 255]);
    }

    /// The vertical pass alone, the cases above stood on end: a column
    /// weighs by overlap down, interpolates up and averages in light, as a
    /// row does across. A pass that read its column with the wrong stride
    /// would mix texels of other columns or rows.
    #[test]
    fn the_vertical_pass_alone_is_the_horizontal_one_transposed() {
        let column = [[0, 0, 0, 255], [0, 0, 0, 0], [0, 0, 0, 255]];
        let alphas = |out: Vec<[u8; 4]>| out.iter().map(|t| t[3]).collect::<Vec<_>>();
        let third = (2.0_f32 / 3.0 * 255.0).round() as u8;
        assert_eq!(alphas(run(&column, [1, 3], false, [1, 2])), [third; 2]);
        let column = [[0, 0, 0, 0], [0, 0, 0, 255]];
        assert_eq!(
            alphas(run(&column, [1, 2], false, [1, 4])),
            [0, 64, 191, 255]
        );
        let column = [[0, 0, 0, 255], [255, 255, 255, 255]];
        assert_eq!(run(&column, [1, 2], false, [1, 1]), [[188, 188, 188, 255]]);
        // Two columns down at once: each keeps its own colour.
        let two = [RED, [0, 0, 255, 255], CLEAR, CLEAR];
        assert_eq!(
            run(&two, [2, 2], false, [2, 1]),
            [[255, 0, 0, 128], [0, 0, 255, 128]]
        );
    }

    /// A resampled flip is exactly the resampled image mirrored.
    #[test]
    fn a_flip_is_the_mirror_of_the_resample() {
        let src: Vec<[u8; 4]> = (0..15u8)
            .map(|i| [i * 17, 255 - i * 9, i * 3, 40 + i * 13])
            .collect();
        let plain = run(&src, [5, 3], false, [3, 2]);
        let flipped = run(&src, [5, 3], true, [3, 2]);
        for row in 0..2 {
            let mirrored: Vec<_> = plain[row * 3..row * 3 + 3].iter().rev().copied().collect();
            assert_eq!(flipped[row * 3..row * 3 + 3], mirrored[..]);
        }
    }

    #[test]
    fn a_bad_size_is_refused() {
        let mut out = vec![1];
        let mut resampler = Resampler::new();
        assert!(!resampler.resample(&[0; 4], [1, 1], false, [0, 1], &mut out));
        assert!(out.is_empty());
        assert!(!resampler.resample(&[0; 3], [1, 1], false, [1, 1], &mut out));
        // Sizes whose products wrap are refused, not passed against a
        // short `src`: 2^31 × 2^31 × 4 wraps to 0 on 64 bits.
        let wide = 1_u32 << 31;
        assert!(!resampler.resample(&[], [wide, wide], false, [1, 1], &mut out));
        assert!(!resampler.resample(&[0; 4], [1, 1], false, [u32::MAX, u32::MAX], &mut out));
        assert!(out.is_empty());
    }

    /// Every byte survives decode then encode, so a filter of weight 1
    /// changes nothing.
    #[test]
    fn encode_inverts_decode() {
        let (decode, table) = (decode_table(), encode_table());
        for byte in 0..=255u8 {
            assert_eq!(encode(table, decode[usize::from(byte)]), byte);
        }
    }

    /// An image past [`KEEP_TEXELS`] gives its scratch back after it.
    #[test]
    fn a_large_image_s_scratch_is_given_back() {
        let mut resampler = Resampler::new();
        let src = image(&vec![RED; 300 * 300]);
        let mut out = Vec::new();
        assert!(resampler.resample(&src, [300, 300], false, [301, 301], &mut out));
        assert_eq!(out.len(), 301 * 301 * 4);
        for (name, capacity) in [
            ("light", resampler.light.capacity()),
            ("across", resampler.across.capacity()),
            ("done", resampler.done.capacity()),
            ("weights", resampler.weights.capacity()),
        ] {
            assert!(capacity <= KEEP_TEXELS, "{name}: {capacity}");
        }
    }

    /// Warm, a resample of no larger an image allocates nothing: every
    /// buffer keeps its capacity.
    #[test]
    fn a_warm_resampler_keeps_its_scratch() {
        let mut resampler = Resampler::new();
        let src = image(&[RED; 64]);
        let mut out = Vec::new();
        assert!(resampler.resample(&src, [8, 8], false, [5, 5], &mut out));
        let held = (
            resampler.light.capacity(),
            resampler.across.capacity(),
            resampler.done.capacity(),
            resampler.weights.capacity(),
            out.capacity(),
        );
        assert!(resampler.resample(&src, [8, 8], true, [5, 5], &mut out));
        assert_eq!(
            held,
            (
                resampler.light.capacity(),
                resampler.across.capacity(),
                resampler.done.capacity(),
                resampler.weights.capacity(),
                out.capacity(),
            )
        );
    }
}
