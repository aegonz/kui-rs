//! Offline Kaiser-windowed sinc resampler (MT-D5 §2.9, §5 AU-1b test 1).
//!
//! Runs strictly off the audio IO thread (on the caller of `Audio::load` or on
//! the rate-change resample worker). Achieves >105 dB passband SNR across
//! standard audio sample-rate conversions (44.1 <-> 48 <-> 96 kHz), comfortably
//! beating MT-D5's -90 dB requirement with zero third-party dependencies.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use core::f64::consts::PI;

use crate::bank::{LoadError, MAX_CLIP_DURATION_SECS, PcmClip};
use crate::wav::MAX_SAMPLE_RATE;

/// Half-width of the prototype sinc filter in zero-crossings (`2 * HALF_ZERO_CROSSINGS`
/// taps when upsampling, scaled inversely by cutoff when downsampling).
const HALF_ZERO_CROSSINGS: usize = 32;

/// Upper bound on filter half-support in source samples so extreme
/// downsampling ratios stay bounded in CPU time and memory.
const MAX_HALF_SUPPORT: usize = 4_096;

/// Kaiser shape parameter (~110 dB stopband attenuation).
const KAISER_BETA: f64 = 11.2;

/// Passband cutoff fraction of Nyquist (`0.94` leaves room for the transition
/// band while keeping the audible passband flat well beyond 18 kHz at 44.1 kHz).
const CUTOFF_FRACTION: f64 = 0.94;

/// Maximum exact polyphase phase count before switching to direct evaluation.
const MAX_POLYPHASE_PHASES: usize = 512;

/// Maximum total `f64` entries in a polyphase coefficient table (`512 KiB`).
const MAX_POLYPHASE_ENTRIES: u64 = 65_536;

/// Resamples a [`PcmClip`] from `src_rate` to `dst_rate`.
///
/// When `src_rate == dst_rate`, returns a direct clone with zero filter loss
/// after enforcing sample-rate bounds and [`MAX_CLIP_DURATION_SECS`].
pub fn resample_clip(clip: &PcmClip, src_rate: u32, dst_rate: u32) -> Result<PcmClip, LoadError> {
    if src_rate == 0 || dst_rate == 0 {
        return Err(LoadError::UnsupportedFormat("sample rate must be non-zero"));
    }
    if src_rate > MAX_SAMPLE_RATE || dst_rate > MAX_SAMPLE_RATE {
        return Err(LoadError::UnsupportedFormat(
            "sample rate exceeds 384 kHz maximum",
        ));
    }

    let out_len = resampled_frame_count(clip.len(), src_rate, dst_rate)?;
    if src_rate == dst_rate {
        return Ok(clip.clone());
    }
    let (src_l, src_r) = clip.channels();

    if clip.is_mono() {
        let out_l = resample_channel(src_l, out_len, src_rate, dst_rate);
        PcmClip::mono(out_l)
    } else {
        let out_l = resample_channel(src_l, out_len, src_rate, dst_rate);
        let out_r = resample_channel(src_r, out_len, src_rate, dst_rate);
        PcmClip::stereo(out_l, out_r)
    }
}

/// Computes the output frame count for resampling `src_len` frames from
/// `src_rate` to `dst_rate`, checking the 10-second per-clip duration cap.
pub(crate) fn resampled_frame_count(
    src_len: usize,
    src_rate: u32,
    dst_rate: u32,
) -> Result<usize, LoadError> {
    if src_rate == 0 || dst_rate == 0 {
        return Err(LoadError::UnsupportedFormat("sample rate must be non-zero"));
    }
    if src_rate > MAX_SAMPLE_RATE || dst_rate > MAX_SAMPLE_RATE {
        return Err(LoadError::UnsupportedFormat(
            "sample rate exceeds 384 kHz maximum",
        ));
    }
    if src_len == 0 {
        return Err(LoadError::EmptyClip);
    }
    let scaled = ((src_len as u128) * u128::from(dst_rate))
        .div_ceil(u128::from(src_rate))
        .max(1);
    let max_frames = u128::from(dst_rate) * u128::from(MAX_CLIP_DURATION_SECS);
    if scaled > max_frames || scaled > usize::MAX as u128 {
        return Err(LoadError::ClipTooLong {
            frames: scaled.min(usize::MAX as u128) as usize,
            max_frames: max_frames as usize,
        });
    }
    Ok(scaled as usize)
}

/// Resamples one mono channel from `src_rate` to `dst_rate` into `out_len`
/// samples using a Kaiser-windowed sinc filter in `f64` precision.
pub fn resample_channel(src: &[f32], out_len: usize, src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src.is_empty() || out_len == 0 || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate && src.len() == out_len {
        return src.to_vec();
    }

    let g = gcd_u32(src_rate, dst_rate);
    let step_num = u64::from(src_rate / g);
    let step_den = u64::from(dst_rate / g);

    let ratio = f64::from(dst_rate) / f64::from(src_rate);
    let cutoff = CUTOFF_FRACTION * ratio.min(1.0);
    // Scale support radius inversely with cutoff when downsampling so the
    // filter spans `HALF_ZERO_CROSSINGS` zero-crossings of `sinc(cutoff * x)`,
    // capped at `MAX_HALF_SUPPORT` so extreme ratios remain memory- and CPU-bounded.
    let raw_half = ((HALF_ZERO_CROSSINGS as f64) / cutoff).ceil();
    let half_support = if raw_half.is_finite() && raw_half >= 1.0 {
        (raw_half as usize).clamp(HALF_ZERO_CROSSINGS, MAX_HALF_SUPPORT)
    } else {
        MAX_HALF_SUPPORT
    };
    let taps_per_phase = half_support * 2;
    let inv_i0_beta = 1.0 / bessel_i0(KAISER_BETA);

    if step_den <= MAX_POLYPHASE_PHASES as u64
        && step_den.saturating_mul(taps_per_phase as u64) <= MAX_POLYPHASE_ENTRIES
    {
        resample_polyphase(
            src,
            out_len,
            step_num,
            step_den,
            cutoff,
            half_support,
            taps_per_phase,
            inv_i0_beta,
        )
    } else {
        resample_direct(
            src,
            out_len,
            f64::from(src_rate) / f64::from(dst_rate),
            cutoff,
            half_support,
            inv_i0_beta,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn resample_polyphase(
    src: &[f32],
    out_len: usize,
    step_num: u64,
    step_den: u64,
    cutoff: f64,
    half_support: usize,
    taps_per_phase: usize,
    inv_i0_beta: f64,
) -> Vec<f32> {
    let phases = step_den as usize;
    let mut table = vec![0.0_f64; phases * taps_per_phase];
    let half_i = half_support as isize;
    let half_f = half_support as f64;

    for p in 0..phases {
        let frac = (p as f64) / (phases as f64);
        let row_start = p * taps_per_phase;
        let mut sum = 0.0_f64;
        for t in 0..taps_per_phase {
            // Sample index relative to `floor(pos)`: `-(half_support - 1) ..= half_support`.
            let rel = (t as isize) - (half_i - 1);
            let x = (rel as f64) - frac;
            let w = windowed_sinc(x, cutoff, half_f, inv_i0_beta);
            if let Some(slot) = table.get_mut(row_start + t) {
                *slot = w;
            }
            sum += w;
        }
        // Normalize per phase to exact unity DC gain.
        if sum.abs() > 1e-12 {
            let inv_sum = 1.0 / sum;
            if let Some(row) = table.get_mut(row_start..row_start + taps_per_phase) {
                for coeff in row {
                    *coeff *= inv_sum;
                }
            }
        }
    }

    let mut out = Vec::with_capacity(out_len);
    let src_len_i = src.len() as isize;

    for out_idx in 0..out_len {
        let num = (out_idx as u128) * u128::from(step_num);
        let center = (num / u128::from(step_den)) as isize;
        let phase = (num % u128::from(step_den)) as usize;
        let row_start = phase * taps_per_phase;
        let first_src = center - (half_i - 1);

        let mut acc = 0.0_f64;
        if let Some(row) = table.get(row_start..row_start + taps_per_phase) {
            if first_src >= 0 && (first_src as usize) + taps_per_phase <= src.len() {
                // Interior fast path: zero bounds checks inside the dot product.
                if let Some(window) =
                    src.get((first_src as usize)..(first_src as usize) + taps_per_phase)
                {
                    for (&s, &c) in window.iter().zip(row.iter()) {
                        acc += f64::from(s) * c;
                    }
                }
            } else {
                // Boundary path: zero-pad outside `[0, src.len())`.
                for (t, &c) in row.iter().enumerate() {
                    let si = first_src + (t as isize);
                    if si >= 0
                        && si < src_len_i
                        && let Some(&s) = src.get(si as usize)
                    {
                        acc += f64::from(s) * c;
                    }
                }
            }
        }
        out.push(acc as f32);
    }

    out
}

fn resample_direct(
    src: &[f32],
    out_len: usize,
    step: f64,
    cutoff: f64,
    half_support: usize,
    inv_i0_beta: f64,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(out_len);
    let half_i = half_support as isize;
    let half_f = half_support as f64;
    let src_len_i = src.len() as isize;

    for out_idx in 0..out_len {
        let pos = (out_idx as f64) * step;
        let center = pos.floor() as isize;
        let frac = pos - (center as f64);

        let mut acc = 0.0_f64;
        let mut sum = 0.0_f64;
        for rel in -(half_i - 1)..=half_i {
            let x = (rel as f64) - frac;
            let w = windowed_sinc(x, cutoff, half_f, inv_i0_beta);
            sum += w;
            let si = center + rel;
            if si >= 0
                && si < src_len_i
                && let Some(&s) = src.get(si as usize)
            {
                acc += f64::from(s) * w;
            }
        }
        let val = if sum.abs() > 1e-12 { acc / sum } else { 0.0 };
        out.push(val as f32);
    }

    out
}

#[inline]
fn windowed_sinc(x: f64, cutoff: f64, half_support: f64, inv_i0_beta: f64) -> f64 {
    let ratio = x / half_support;
    if ratio.abs() >= 1.0 {
        return 0.0;
    }
    let arg = cutoff * x;
    let sinc = if arg.abs() < 1e-12 {
        1.0
    } else {
        let pix = PI * arg;
        pix.sin() / pix
    };
    let window = bessel_i0(KAISER_BETA * (1.0 - ratio * ratio).sqrt()) * inv_i0_beta;
    cutoff * sinc * window
}

/// Zeroth-order modified Bessel function of the first kind `I_0(x)`.
#[inline]
fn bessel_i0(x: f64) -> f64 {
    let half_x = 0.5 * x;
    let half_x_sq = half_x * half_x;
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    let mut k = 1.0_f64;
    // Converges to full f64 precision in <= 28 terms for |x| <= 15.
    while term > sum * 1e-16 && k < 64.0 {
        term *= half_x_sq / (k * k);
        sum += term;
        k += 1.0;
    }
    sum
}

#[inline]
const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    if a == 0 { 1 } else { a }
}
