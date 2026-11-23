//! IEEE half-precision packing for record fields that hold two f16 in one
//! `u32` (a quad's corner radii and its shadow's sigma and spread).
//!
//! WGSL reads them with `unpack2x16float`, which is core WGSL and needs no
//! f16 feature: the first value is the low 16 bits.
//!
//! A packed pair goes only in a `u32` word, never in an `f32` field. When
//! the high value is zero the word is an f32 subnormal, which a GPU may
//! flush to zero; and some pairs are an f32 NaN, which never compares
//! equal, so a record holding one would always look changed.

/// The f16 bit pattern nearest to `value`, ties to even, the way the GPU
/// would round it. Values past the f16 range become infinity; NaN stays
/// NaN.
pub const fn from_f32(value: f32) -> u16 {
    let x = value.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xFF) as i32;
    let man = x & 0x007F_FFFF;
    if exp == 0xFF {
        if man == 0 {
            return sign | 0x7C00;
        }
        // A quiet NaN that keeps the top payload bits.
        return sign | 0x7E00 | (man >> 13) as u16;
    }
    // The f16 biased exponent.
    let e = exp - 127 + 15;
    if e >= 0x1F {
        return sign | 0x7C00;
    }
    if e <= 0 {
        // Subnormal in f16 (or zero): the value is m16 * 2^-24.
        if e < -10 {
            return sign;
        }
        let m = man | 0x0080_0000;
        let shift = (14 - e) as u32;
        let half = m >> shift;
        let rem = m & ((1 << shift) - 1);
        let halfway = 1 << (shift - 1);
        let round = rem > halfway || (rem == halfway && (half & 1) == 1);
        return sign | (half + round as u32) as u16;
    }
    let half = ((e as u32) << 10) | (man >> 13);
    let rem = man & 0x1FFF;
    let round = rem > 0x1000 || (rem == 0x1000 && (half & 1) == 1);
    // A carry out of the mantissa bumps the exponent, up to infinity.
    sign | (half + round as u32) as u16
}

/// The f32 value of an f16 bit pattern (exact: every f16 is an f32).
pub const fn to_f32(bits: u16) -> f32 {
    let negative = bits & 0x8000 != 0;
    let sign = ((bits as u32) & 0x8000) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let man = (bits & 0x03FF) as u32;
    if exp == 0 {
        let magnitude = man as f32 * (1.0 / 16_777_216.0);
        return if negative { -magnitude } else { magnitude };
    }
    let out = if exp == 0x1F {
        sign | 0x7F80_0000 | (man << 13)
    } else {
        sign | ((exp + 112) << 23) | (man << 13)
    };
    f32::from_bits(out)
}

/// Two values as f16 in one word, `lo` in bits 0-15 and `hi` in bits
/// 16-31, as `unpack2x16float` reads them.
pub const fn pack2(lo: f32, hi: f32) -> u32 {
    from_f32(lo) as u32 | (from_f32(hi) as u32) << 16
}

/// The two f32 values of a word written by [`pack2`].
pub const fn unpack2(word: u32) -> (f32, f32) {
    (to_f32(word as u16), to_f32((word >> 16) as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_f16_round_trips_through_f32() {
        for bits in 0..=u16::MAX {
            let value = to_f32(bits);
            if value.is_nan() {
                assert!(to_f32(from_f32(value)).is_nan(), "{bits:#06x}");
            } else {
                assert_eq!(from_f32(value), bits, "{bits:#06x} -> {value}");
            }
        }
    }

    #[test]
    fn rounding_is_nearest_even() {
        assert_eq!(from_f32(1.0), 0x3C00);
        assert_eq!(from_f32(-2.0), 0xC000);
        assert_eq!(from_f32(65504.0), 0x7BFF);
        assert_eq!(
            from_f32(65520.0),
            0x7C00,
            "halfway past the largest f16 rounds to infinity"
        );
        assert_eq!(
            from_f32(1.0 + 1.0 / 2048.0),
            0x3C00,
            "a tie goes to the even mantissa"
        );
        assert_eq!(
            from_f32(1.0 + 3.0 / 2048.0),
            0x3C02,
            "a tie goes to the even mantissa"
        );
        assert_eq!(from_f32(1.0 + 1.0 / 2048.0 + 1.0 / 65536.0), 0x3C01);
        assert_eq!(from_f32(2f32.powi(-24)), 0x0001, "the smallest subnormal");
        assert_eq!(
            from_f32(2f32.powi(-25)),
            0x0000,
            "half the smallest subnormal ties to 0"
        );
        assert_eq!(from_f32(1.5 * 2f32.powi(-25)), 0x0001);
        assert_eq!(from_f32(2f32.powi(-14)), 0x0400, "the smallest normal");
        assert_eq!(from_f32(f32::INFINITY), 0x7C00);
        assert_eq!(from_f32(1.0e10), 0x7C00);
        assert_eq!(from_f32(-0.0), 0x8000);
    }

    #[test]
    fn pack2_puts_the_first_value_low() {
        let word = pack2(1.0, -2.0);
        assert_eq!(word, 0xC000_3C00);
        assert_eq!(unpack2(word), (1.0, -2.0));
    }
}
