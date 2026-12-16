//! Portable scalar audio mixer and bit-exact `aarch64` NEON twin (MT-D5 §2.9,
//! rulings ledger §5).
//!
//! Both kernels compute `dst[i] + src[i] * gain` with separate multiply and add
//! (`vmulq_f32` then `vaddq_f32`, never fused `vfmaq_f32`) so NEON matches the
//! scalar oracle to the exact bit on every sample.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

/// Scalar accumulate: `dst[i] = dst[i] + src[i] * gain`.
#[inline]
pub fn mix_add_scalar(dst: &mut [f32], src: &[f32], gain: f32) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d += s * gain;
    }
}

/// Scalar linearly ramped accumulate:
/// `dst[i] = dst[i] + src[i] * (start_gain + step_gain * i)`. The active
/// kernel off `aarch64`; on it, the NEON twin's oracle for the tests.
#[cfg(any(test, feature = "testing", not(target_arch = "aarch64")))]
#[inline]
pub fn mix_add_ramp_scalar(dst: &mut [f32], src: &[f32], start_gain: f32, step_gain: f32) {
    for (i, (d, &s)) in dst.iter_mut().zip(src.iter()).enumerate() {
        let g = start_gain + step_gain * (i as f32);
        *d += s * g;
    }
}

/// Scalar hard clamp to `[-1.0, 1.0]`, preserving signed zero and matching
/// NEON `vminq_f32(vmaxq_f32(v, -1.0), 1.0)` bit-for-bit across all finite
/// values, `±0.0` and `±Inf`.
///
/// Production PCM (`PcmClip`) and gain (`Audio::set_gain`) reject non-finite
/// values, so NaN inputs cannot reach the IO mixer.
#[inline]
pub fn clamp_scalar(buf: &mut [f32]) {
    for s in buf.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
}

/// `aarch64` NEON accumulate twin: `vaddq_f32(dst, vmulq_f32(src, gain))`.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
#[inline]
pub fn mix_add_neon(dst: &mut [f32], src: &[f32], gain: f32) {
    use core::arch::aarch64::{vaddq_f32, vdupq_n_f32, vld1q_f32, vmulq_f32, vst1q_f32};

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let d_ptr = dst.as_mut_ptr();
    let s_ptr = src.as_ptr();

    // SAFETY: `aarch64` mandates NEON (AdvSIMD). Every load/store offset is
    // strictly within `0..len <= dst.len().min(src.len())`. `dst` and `src`
    // cannot alias because `dst` is `&mut [f32]` and `src` is `&[f32]`.
    unsafe {
        let g_vec = vdupq_n_f32(gain);
        while i + 8 <= len {
            let s0 = vld1q_f32(s_ptr.add(i));
            let s1 = vld1q_f32(s_ptr.add(i + 4));
            let d0 = vld1q_f32(d_ptr.add(i));
            let d1 = vld1q_f32(d_ptr.add(i + 4));
            let p0 = vmulq_f32(s0, g_vec);
            let p1 = vmulq_f32(s1, g_vec);
            let r0 = vaddq_f32(d0, p0);
            let r1 = vaddq_f32(d1, p1);
            vst1q_f32(d_ptr.add(i), r0);
            vst1q_f32(d_ptr.add(i + 4), r1);
            i += 8;
        }
        while i + 4 <= len {
            let s0 = vld1q_f32(s_ptr.add(i));
            let d0 = vld1q_f32(d_ptr.add(i));
            let p0 = vmulq_f32(s0, g_vec);
            let r0 = vaddq_f32(d0, p0);
            vst1q_f32(d_ptr.add(i), r0);
            i += 4;
        }
    }

    if let (Some(d_tail), Some(s_tail)) = (dst.get_mut(i..len), src.get(i..len)) {
        mix_add_scalar(d_tail, s_tail, gain);
    }
}

/// `aarch64` NEON ramped accumulate twin, bit-exact with `mix_add_ramp_scalar`.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
#[inline]
pub fn mix_add_ramp_neon(dst: &mut [f32], src: &[f32], start_gain: f32, step_gain: f32) {
    use core::arch::aarch64::{vaddq_f32, vdupq_n_f32, vld1q_f32, vmulq_f32, vst1q_f32};

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let d_ptr = dst.as_mut_ptr();
    let s_ptr = src.as_ptr();
    let lane_offsets: [f32; 4] = [0.0, 1.0, 2.0, 3.0];

    // SAFETY: `aarch64` mandates NEON; every load/store offset is strictly
    // within `0..len <= dst.len().min(src.len())` and `lane_offsets` has 4
    // `f32` elements.
    unsafe {
        let start_v = vdupq_n_f32(start_gain);
        let step_v = vdupq_n_f32(step_gain);
        let lanes_v = vld1q_f32(lane_offsets.as_ptr());
        while i + 4 <= len {
            let idx = vaddq_f32(vdupq_n_f32(i as f32), lanes_v);
            let g_vec = vaddq_f32(start_v, vmulq_f32(step_v, idx));
            let s0 = vld1q_f32(s_ptr.add(i));
            let d0 = vld1q_f32(d_ptr.add(i));
            let p0 = vmulq_f32(s0, g_vec);
            let r0 = vaddq_f32(d0, p0);
            vst1q_f32(d_ptr.add(i), r0);
            i += 4;
        }
    }

    if let (Some(d_tail), Some(s_tail)) = (dst.get_mut(i..len), src.get(i..len)) {
        for (off, (d, &s)) in d_tail.iter_mut().zip(s_tail.iter()).enumerate() {
            let g = start_gain + step_gain * ((i + off) as f32);
            *d += s * g;
        }
    }
}

/// `aarch64` NEON hard clamp to `[-1.0, 1.0]`, bit-exact with [`clamp_scalar`]
/// across all finite values, `±0.0` and `±Inf`.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
#[inline]
pub fn clamp_neon(buf: &mut [f32]) {
    use core::arch::aarch64::{vdupq_n_f32, vld1q_f32, vmaxq_f32, vminq_f32, vst1q_f32};

    let len = buf.len();
    let mut i = 0usize;
    let ptr = buf.as_mut_ptr();

    // SAFETY: `aarch64` mandates NEON; every load/store offset is strictly
    // within `0..len == buf.len()`.
    unsafe {
        let lo = vdupq_n_f32(-1.0);
        let hi = vdupq_n_f32(1.0);
        while i + 8 <= len {
            let v0 = vld1q_f32(ptr.add(i));
            let v1 = vld1q_f32(ptr.add(i + 4));
            let c0 = vminq_f32(vmaxq_f32(v0, lo), hi);
            let c1 = vminq_f32(vmaxq_f32(v1, lo), hi);
            vst1q_f32(ptr.add(i), c0);
            vst1q_f32(ptr.add(i + 4), c1);
            i += 8;
        }
        while i + 4 <= len {
            let v0 = vld1q_f32(ptr.add(i));
            let c0 = vminq_f32(vmaxq_f32(v0, lo), hi);
            vst1q_f32(ptr.add(i), c0);
            i += 4;
        }
    }

    if let Some(tail) = buf.get_mut(i..len) {
        clamp_scalar(tail);
    }
}

/// Active accumulate kernel: NEON on `aarch64`, scalar elsewhere.
#[inline]
pub(crate) fn mix_add(dst: &mut [f32], src: &[f32], gain: f32) {
    #[cfg(target_arch = "aarch64")]
    {
        mix_add_neon(dst, src, gain);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        mix_add_scalar(dst, src, gain);
    }
}

/// Active ramped accumulate kernel: NEON on `aarch64`, scalar elsewhere.
#[inline]
pub(crate) fn mix_add_ramp(dst: &mut [f32], src: &[f32], start_gain: f32, step_gain: f32) {
    #[cfg(target_arch = "aarch64")]
    {
        mix_add_ramp_neon(dst, src, start_gain, step_gain);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        mix_add_ramp_scalar(dst, src, start_gain, step_gain);
    }
}

/// Active hard clamp to `[-1.0, 1.0]`: NEON on `aarch64`, scalar elsewhere.
#[inline]
pub(crate) fn clamp(buf: &mut [f32]) {
    #[cfg(target_arch = "aarch64")]
    {
        clamp_neon(buf);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        clamp_scalar(buf);
    }
}
