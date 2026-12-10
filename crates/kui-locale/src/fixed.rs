//! [`Fixed`], the one exact decimal, and its `Display`.

use std::fmt;

/// The most decimals a [`Fixed`] holds: `10^18` is the largest power of ten
/// an `i64` holds.
pub const MAX_SCALE: u8 = 18;

/// Powers of ten up to `10^MAX_SCALE`.
pub(crate) const POW10: [u64; MAX_SCALE as usize + 1] = {
    let mut out = [1_u64; MAX_SCALE as usize + 1];
    let mut i = 1;
    while i < out.len() {
        out[i] = out[i - 1] * 10;
        i += 1;
    }
    out
};

/// The most bytes [`write_digits`] writes: an `i64`'s 19 digits, or, with
/// decimals, 19 digits and the point (18 whole digits, the point and one
/// decimal), or `0.` and 18 decimals.
const DIGITS: usize = 20;

/// An exact decimal, `raw × 10^-scale`: the one exact type for every amount
/// in KUI (`Fixed { raw: 295, scale: 2 }` is 2.95).
///
/// kui-core formats it (`Num::scaled`) and snaps and steps it (`Steps`),
/// both in integers.
///
/// Equality and hashing are by representation: 2.9 (`raw: 29, scale: 1`)
/// and 2.90 (`raw: 290, scale: 2`) show differently, so a cell holding one
/// marks its readers when it becomes the other. A scale past [`MAX_SCALE`]
/// is no number: it formats as `"--"`, and kui-core's `Steps` leaves it as
/// it is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Fixed {
    /// The digits.
    pub raw: i64,
    /// How many of the digits are decimals.
    pub scale: u8,
}

impl Fixed {
    /// Zero, with no decimals.
    pub const ZERO: Self = Self { raw: 0, scale: 0 };

    /// `raw × 10^-scale`.
    #[inline]
    #[must_use]
    pub const fn new(raw: i64, scale: u8) -> Self {
        Self { raw, scale }
    }

    /// The same number with `scale` decimals: `None` when that is fewer than
    /// it has, more than [`MAX_SCALE`], or its digits pass the `i64` range.
    #[must_use]
    pub const fn rescale(self, scale: u8) -> Option<Self> {
        if scale < self.scale || scale > MAX_SCALE {
            return None;
        }
        #[expect(
            clippy::cast_possible_wrap,
            reason = "10^18, the largest entry, is below i64::MAX"
        )]
        let factor = POW10[(scale - self.scale) as usize] as i64;
        match self.raw.checked_mul(factor) {
            Some(raw) => Some(Self { raw, scale }),
            None => None,
        }
    }
}

/// The number's own digits, exact, formatted as a number: the same bytes
/// kui-core's `Num::scaled` writes.
///
/// A precision adds trailing zeros up to that many decimals and never takes
/// a digit away: `{:.2}` of 3.1 is `"3.10"` and of 2.955 still `"2.955"`,
/// for a format string never rounds an amount. `{:+}` signs a positive
/// value, and leaves zero unsigned. A width pads as a number's does:
/// right-aligned unless the format aligns it (`{:<8}`, `{:^8}`), in the
/// format's fill, and `{:08}` puts the zeros after the sign. A value that
/// is no number (a scale past [`MAX_SCALE`]) writes `"--"`, padded with the
/// fill, never zeros.
impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let number = self.scale <= MAX_SCALE;
        let mut buf = [0_u8; DIGITS];
        let (sign, digits) = if number {
            let sign = if self.raw < 0 {
                "-"
            } else if f.sign_plus() && self.raw != 0 {
                "+"
            } else {
                ""
            };
            let start = write_digits(self.raw.unsigned_abs(), self.scale, &mut buf);
            // ASCII digits and a point: never an error.
            let digits = std::str::from_utf8(&buf[start..]).map_err(|_| fmt::Error)?;
            (sign, digits)
        } else {
            ("", "--")
        };
        let zeros = match f.precision() {
            Some(decimals) if number => decimals.saturating_sub(usize::from(self.scale)),
            _ => 0,
        };
        let point = zeros > 0 && self.scale == 0;
        // ASCII: one byte a character.
        let len = sign.len() + digits.len() + usize::from(point) + zeros;
        let pad = f.width().map_or(0, |width| width.saturating_sub(len));
        let zero_pad = if number && f.sign_aware_zero_pad() {
            pad
        } else {
            0
        };
        let side = pad - zero_pad;
        let (before, after) = match f.align() {
            Some(fmt::Alignment::Left) => (0, side),
            Some(fmt::Alignment::Center) => (side / 2, side - side / 2),
            Some(fmt::Alignment::Right) | None => (side, 0),
        };
        let fill = f.fill();
        write_n(f, fill, before)?;
        f.write_str(sign)?;
        write_n(f, '0', zero_pad)?;
        f.write_str(digits)?;
        if point {
            f.write_str(".")?;
        }
        write_n(f, '0', zeros)?;
        write_n(f, fill, after)
    }
}

/// `magnitude × 10^-scale` as ASCII digits, with a `.` before the decimals
/// when there are any, written right-aligned into `buf`: returns where they
/// start. `scale` is at most [`MAX_SCALE`].
fn write_digits(mut magnitude: u64, scale: u8, buf: &mut [u8; DIGITS]) -> usize {
    let mut pos = DIGITS;
    for _ in 0..scale {
        pos -= 1;
        buf[pos] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
    }
    if scale > 0 {
        pos -= 1;
        buf[pos] = b'.';
    }
    loop {
        pos -= 1;
        buf[pos] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 {
            return pos;
        }
    }
}

/// `c`, `n` times.
fn write_n(f: &mut fmt::Formatter<'_>, c: char, n: usize) -> fmt::Result {
    for _ in 0..n {
        fmt::Write::write_char(f, c)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn fx(raw: i64, scale: u8) -> Fixed {
        Fixed::new(raw, scale)
    }

    /// The digits by another route: `|raw|` as text, zero-padded to one
    /// more digit than the decimals, with the point put in.
    fn reference(raw: i64, scale: u8) -> String {
        let digits = raw.unsigned_abs().to_string();
        let width = usize::from(scale) + 1;
        let digits = format!("{digits:0>width$}");
        let (whole, decimals) = digits.split_at(digits.len() - usize::from(scale));
        let sign = if raw < 0 { "-" } else { "" };
        if scale == 0 {
            format!("{sign}{whole}")
        } else {
            format!("{sign}{whole}.{decimals}")
        }
    }

    #[test]
    fn rescale_keeps_the_number_or_refuses() {
        assert_eq!(fx(295, 2).rescale(4), Some(fx(29_500, 4)));
        assert_eq!(fx(295, 2).rescale(2), Some(fx(295, 2)));
        assert_eq!(fx(295, 2).rescale(1), None, "fewer decimals");
        assert_eq!(fx(1, 0).rescale(19), None, "past MAX_SCALE");
        assert_eq!(fx(10, 0).rescale(18), None, "past the i64 range");
        assert_eq!(
            fx(9, 0).rescale(18),
            Some(fx(9_000_000_000_000_000_000, 18)),
            "10^18 × 9 fits"
        );
        assert_eq!(fx(1, 0).rescale(MAX_SCALE), Some(fx(POW10[18] as i64, 18)));
        assert_ne!(fx(29, 1), fx(290, 2), "equality is by representation");
    }

    /// `Display` writes the number's own digits and pads as a number:
    /// right-aligned by default, or as the format aligns it.
    #[test]
    fn fixed_display_pads() {
        assert_eq!(format!("{}", fx(295, 2)), "2.95");
        assert_eq!(
            format!("{:>6}|{:<6}|", fx(295, 2), fx(-5, 1)),
            "  2.95|-0.5  |"
        );
        assert_eq!(format!("{:6}|", fx(295, 2)), "  2.95|", "right by default");
        assert_eq!(format!("{:^8}|", fx(31, 1)), "  3.1   |");
        assert_eq!(format!("{:*>8}", fx(31, 1)), "*****3.1");
        assert_eq!(
            format!("{:08}", fx(-31, 1)),
            "-00003.1",
            "zeros after the sign"
        );
        assert_eq!(format!("{:2}", fx(12_345, 2)), "123.45", "never cut");
        // No number: `--`, padded with the fill, never with zeros.
        assert_eq!(
            format!("{:06.2}|{:<4}|", fx(1, 19), fx(1, 19)),
            "    --|--  |"
        );
    }

    /// A precision adds zeros and never takes a digit away; `{:+}` signs a
    /// positive value and leaves zero unsigned.
    #[test]
    fn fixed_display_precision_and_sign() {
        assert_eq!(format!("{:.2}", fx(12_345, 2)), "123.45");
        assert_eq!(format!("{:.2}", fx(31, 1)), "3.10");
        assert_eq!(format!("{:.3}", fx(-1_005, 2)), "-10.050");
        assert_eq!(format!("{:.2}", fx(7, 0)), "7.00");
        assert_eq!(format!("{:.0}", fx(7, 0)), "7");
        assert_eq!(format!("{:.1}", fx(295, 2)), "2.95", "never rounded");
        assert_eq!(format!("{:.0}", fx(2_955, 3)), "2.955");
        assert_eq!(format!("{:.20}", fx(5, 18)), "0.00000000000000000500");
        assert_eq!(format!("{:+}", fx(5, 2)), "+0.05");
        assert_eq!(format!("{:+}", fx(-5, 2)), "-0.05");
        assert_eq!(format!("{:+}", fx(0, 2)), "0.00", "zero stays unsigned");
        assert_eq!(format!("{:+.3}", fx(5, 2)), "+0.050");
        assert_eq!(format!("{:+08.2}", fx(31, 1)), "+0003.10");
        assert_eq!(
            format!("{:>8.2}|{:<8.2}|", fx(31, 1), fx(-31, 1)),
            "    3.10|-3.10   |"
        );
        assert_eq!(format!("{}", fx(1, 19)), "--");
        assert_eq!(format!("{:+}", fx(-1, 255)), "--", "no number, no sign");
    }

    /// The writer's digits equal the reference's at every scale, for the
    /// `i64` edges (the longest text, [`DIGITS`]) and a seeded sweep.
    #[test]
    fn digits_match_the_reference_at_every_scale() {
        let mut values = vec![i64::MAX, i64::MIN, i64::MIN + 1];
        // Each digit count's edges, both signs: 10^k - 1 and 10^k.
        for &p in &POW10 {
            let p = p.cast_signed();
            values.extend([p - 1, p, 1 - p, -p]);
        }
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..2_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            // A spread of magnitudes (shift away 0 to 63 bits), and a sign
            // from a bit the shift does not read.
            let v = (state >> (state % 64)).cast_signed();
            values.push(if state & 64 == 0 { v } else { v.wrapping_neg() });
        }
        for &raw in &values {
            for scale in 0..=MAX_SCALE {
                assert_eq!(
                    format!("{}", fx(raw, scale)),
                    reference(raw, scale),
                    "raw {raw} scale {scale}"
                );
            }
        }
        let longest = (0..=MAX_SCALE)
            .map(|scale| format!("{}", fx(i64::MIN, scale)).len())
            .max();
        assert_eq!(longest, Some(DIGITS + 1), "the sign and DIGITS bytes");
    }
}
