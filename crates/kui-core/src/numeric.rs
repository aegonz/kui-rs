//! Zero-allocation numeric formatting ([`Num`], [`NumBuf`]) for
//! [`PaintCx::numeric`](crate::phase::PaintCx::numeric) and
//! [`MeasureCx::numeric`](crate::phase::MeasureCx::numeric).
//!
//! Every formatted output consists strictly of ASCII bytes from `kui-text`'s
//! numeric alphabet (`0-9 . , - + % : ( )` and space) inside a fixed-capacity
//! inline [`NumBuf`]: `Copy`, `PartialEq`, `Eq`, and `Hash`, so apps can store
//! it directly inside a [`Memo`](crate::phase::Memo) to backdate sub-precision
//! ticks before Measure or Paint ever run.

use std::fmt;

/// Maximum byte length of a formatted [`NumBuf`]: comfortably holds any `i64`
/// or `u64` with thousands grouping (26 bytes) or a 15-digit grouped fixed-point
/// number with sign, 9 decimals, and suffix.
pub const MAX_NUM_BYTES: usize = 48;

/// Maximum decimal places formatted by [`Num::fixed`] and its siblings.
const MAX_DECIMALS: u8 = 9;

/// Powers of ten up to `10^MAX_DECIMALS`, as `u128` and `f64`.
const POW10_U128: [u128; 10] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
];
const POW10_F64: [f64; 10] = [
    1.0,
    10.0,
    100.0,
    1_000.0,
    10_000.0,
    100_000.0,
    1_000_000.0,
    10_000_000.0,
    100_000_000.0,
    1_000_000_000.0,
];

/// Inline ASCII byte buffer holding a formatted numeric string (`Copy`,
/// `PartialEq`, `Eq`, `Hash`, zero heap allocations).
///
/// Storing a `NumBuf` inside a [`Memo`](crate::phase::Memo) backdates any
/// underlying value tick that formats to identical bytes (for example a price
/// moving within the sub-cent noise below its displayed precision).
#[derive(Clone, Copy, Eq)]
pub struct NumBuf {
    bytes: [u8; MAX_NUM_BYTES],
    len: u8,
}

impl NumBuf {
    /// An empty buffer.
    pub const EMPTY: Self = Self {
        bytes: [0; MAX_NUM_BYTES],
        len: 0,
    };

    /// Build a buffer from an ASCII byte slice up to [`MAX_NUM_BYTES`] long;
    /// returns `None` when `bytes` is longer or contains non-ASCII bytes.
    #[must_use]
    pub const fn from_ascii(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_NUM_BYTES {
            return None;
        }
        let mut out = [0_u8; MAX_NUM_BYTES];
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] >= 0x80 {
                return None;
            }
            out[i] = bytes[i];
            i += 1;
        }
        Some(Self {
            bytes: out,
            len: bytes.len() as u8,
        })
    }

    /// The formatted bytes.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    /// The formatted ASCII string.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes()).expect("NumBuf holds ASCII bytes only")
    }

    /// Byte length.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether the buffer is empty.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl PartialEq for NumBuf {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl std::hash::Hash for NumBuf {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_bytes().hash(state);
    }
}

impl fmt::Debug for NumBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for NumBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which numeric payload [`Num`] formats.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Float { value: f64, decimals: u8 },
    Int(i64),
    Uint(u64),
    Preformatted(NumBuf),
}

/// A formatted numeric value for
/// [`PaintCx::numeric`](crate::phase::PaintCx::numeric) and
/// [`MeasureCx::numeric`](crate::phase::MeasureCx::numeric).
///
/// `Copy` and stack-formatted with zero heap allocations. Non-finite floats
/// (`NaN`, `±∞`) and out-of-range magnitudes format as `"--"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Num {
    kind: Kind,
    plus: bool,
    grouped: bool,
    percent: bool,
}

/// Leading sign emitted by [`format_scaled`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    None,
    Minus,
    Plus,
}

impl Num {
    /// Fixed-point decimal (`value` rounded to `decimals` places, clamped at
    /// `9`; negative zero normalizes to positive zero).
    #[inline]
    #[must_use]
    pub const fn fixed(value: f64, decimals: u8) -> Self {
        Self {
            kind: Kind::Float { value, decimals },
            plus: false,
            grouped: false,
            percent: false,
        }
    }

    /// Fixed-point decimal with an explicit leading `+` for positive values
    /// (`-` for negative, no sign for zero).
    #[inline]
    #[must_use]
    pub const fn signed(value: f64, decimals: u8) -> Self {
        Self {
            kind: Kind::Float { value, decimals },
            plus: true,
            grouped: false,
            percent: false,
        }
    }

    /// Fixed-point percentage (`"12.34%"`).
    #[inline]
    #[must_use]
    pub const fn percent(value: f64, decimals: u8) -> Self {
        Self {
            kind: Kind::Float { value, decimals },
            plus: false,
            grouped: false,
            percent: true,
        }
    }

    /// Signed fixed-point percentage (`"+0.42%"` / `"-0.42%"` / `"0.00%"`).
    #[inline]
    #[must_use]
    pub const fn signed_percent(value: f64, decimals: u8) -> Self {
        Self {
            kind: Kind::Float { value, decimals },
            plus: true,
            grouped: false,
            percent: true,
        }
    }

    /// Exact signed integer.
    #[inline]
    #[must_use]
    pub const fn int(value: i64) -> Self {
        Self {
            kind: Kind::Int(value),
            plus: false,
            grouped: false,
            percent: false,
        }
    }

    /// Exact unsigned integer.
    #[inline]
    #[must_use]
    pub const fn uint(value: u64) -> Self {
        Self {
            kind: Kind::Uint(value),
            plus: false,
            grouped: false,
            percent: false,
        }
    }

    /// Wrap an already-formatted [`NumBuf`] (for example from a `Memo<NumBuf>`).
    #[inline]
    #[must_use]
    pub const fn from_buf(buf: NumBuf) -> Self {
        Self {
            kind: Kind::Preformatted(buf),
            plus: false,
            grouped: false,
            percent: false,
        }
    }

    /// Insert ASCII `,` thousands separators in the integer part.
    #[inline]
    #[must_use]
    pub const fn grouped(mut self) -> Self {
        self.grouped = true;
        self
    }

    /// Show an explicit leading `+` for strictly positive values.
    #[inline]
    #[must_use]
    pub const fn with_sign(mut self) -> Self {
        self.plus = true;
        self
    }

    /// Append a trailing `%` sign.
    #[inline]
    #[must_use]
    pub const fn with_percent(mut self) -> Self {
        self.percent = true;
        self
    }

    /// Format into an inline [`NumBuf`] without allocating.
    #[inline]
    #[must_use]
    pub fn format(self) -> NumBuf {
        match self.kind {
            Kind::Preformatted(buf) => buf,
            Kind::Int(v) => {
                let sign = if v < 0 {
                    Sign::Minus
                } else if self.plus && v != 0 {
                    Sign::Plus
                } else {
                    Sign::None
                };
                format_scaled(
                    u128::from(v.unsigned_abs()),
                    0,
                    sign,
                    self.grouped,
                    self.percent,
                )
            }
            Kind::Uint(v) => {
                let sign = if self.plus && v != 0 {
                    Sign::Plus
                } else {
                    Sign::None
                };
                format_scaled(u128::from(v), 0, sign, self.grouped, self.percent)
            }
            Kind::Float { value, decimals } => {
                if !value.is_finite() {
                    return placeholder();
                }
                let decimals = decimals.min(MAX_DECIMALS);
                let neg = value.is_sign_negative();
                let abs = value.abs();
                let scaled_f = (abs * POW10_F64[usize::from(decimals)]).round();
                // Keep integer extraction well inside `u128` and `MAX_NUM_BYTES`.
                if !scaled_f.is_finite() || scaled_f >= 1e24 {
                    return placeholder();
                }
                let scaled = scaled_f as u128;
                let sign = if neg && scaled != 0 {
                    Sign::Minus
                } else if self.plus && scaled != 0 {
                    Sign::Plus
                } else {
                    Sign::None
                };
                format_scaled(scaled, decimals, sign, self.grouped, self.percent)
            }
        }
    }
}

impl From<NumBuf> for Num {
    #[inline]
    fn from(buf: NumBuf) -> Self {
        Self::from_buf(buf)
    }
}

/// Placeholder for non-finite or out-of-range values: strictly in `ALPHABET`.
#[inline]
const fn placeholder() -> NumBuf {
    let mut bytes = [0_u8; MAX_NUM_BYTES];
    bytes[0] = b'-';
    bytes[1] = b'-';
    NumBuf { bytes, len: 2 }
}

/// Format `scaled = |value| * 10^decimals` into a [`NumBuf`] without
/// allocating.
fn format_scaled(scaled: u128, decimals: u8, sign: Sign, grouped: bool, percent: bool) -> NumBuf {
    let scale = POW10_U128[usize::from(decimals)];
    let mut int_part = scaled / scale;
    let mut frac_part = scaled % scale;

    // Build right-to-left in a scratch array, then copy forward into `NumBuf`.
    let mut rev = [0_u8; MAX_NUM_BYTES];
    let mut pos = MAX_NUM_BYTES;
    let mut push = |b: u8| {
        pos -= 1;
        rev[pos] = b;
    };

    if percent {
        push(b'%');
    }
    if decimals > 0 {
        for _ in 0..decimals {
            push(b'0' + (frac_part % 10) as u8);
            frac_part /= 10;
        }
        push(b'.');
    }
    if int_part == 0 {
        push(b'0');
    } else {
        let mut digits = 0_u8;
        while int_part > 0 {
            if grouped && digits > 0 && digits.is_multiple_of(3) {
                push(b',');
            }
            push(b'0' + (int_part % 10) as u8);
            int_part /= 10;
            digits += 1;
        }
    }
    match sign {
        Sign::None => {}
        Sign::Minus => push(b'-'),
        Sign::Plus => push(b'+'),
    }

    let len = MAX_NUM_BYTES - pos;
    let mut bytes = [0_u8; MAX_NUM_BYTES];
    bytes[..len].copy_from_slice(&rev[pos..]);
    NumBuf {
        bytes,
        len: len as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_signed_percent_and_grouping_format_cleanly() {
        assert_eq!(Num::fixed(187.42, 2).format().as_str(), "187.42");
        assert_eq!(Num::fixed(-187.42, 2).format().as_str(), "-187.42");
        assert_eq!(Num::fixed(-0.0, 2).format().as_str(), "0.00");
        assert_eq!(Num::fixed(-0.001, 2).format().as_str(), "0.00");
        assert_eq!(Num::fixed(99.996, 2).format().as_str(), "100.00");
        assert_eq!(
            Num::fixed(999.999, 2).grouped().format().as_str(),
            "1,000.00"
        );
        assert_eq!(
            Num::fixed(1_234_567.89, 2).grouped().format().as_str(),
            "1,234,567.89"
        );
        assert_eq!(
            Num::fixed(-1_234_567.89, 2).grouped().format().as_str(),
            "-1,234,567.89"
        );
        assert_eq!(Num::fixed(42.0, 0).format().as_str(), "42");
        assert_eq!(Num::signed(1.25, 2).format().as_str(), "+1.25");
        assert_eq!(Num::signed(-1.25, 2).format().as_str(), "-1.25");
        assert_eq!(Num::signed(0.0, 2).format().as_str(), "0.00");
        assert_eq!(Num::signed(-0.001, 2).format().as_str(), "0.00");
        assert_eq!(Num::percent(12.34, 2).format().as_str(), "12.34%");
        assert_eq!(Num::signed_percent(0.42, 2).format().as_str(), "+0.42%");
        assert_eq!(Num::signed_percent(-0.42, 2).format().as_str(), "-0.42%");
        assert_eq!(Num::signed_percent(0.0, 2).format().as_str(), "0.00%");
    }

    #[test]
    fn ints_extremes_and_non_finite_values_stay_in_alphabet() {
        assert_eq!(Num::int(0).format().as_str(), "0");
        assert_eq!(Num::int(0).with_sign().format().as_str(), "0");
        assert_eq!(Num::int(42).with_sign().format().as_str(), "+42");
        assert_eq!(Num::int(-42).format().as_str(), "-42");
        assert_eq!(Num::int(i64::MIN).format().as_str(), "-9223372036854775808");
        assert_eq!(
            Num::int(i64::MIN).grouped().format().as_str(),
            "-9,223,372,036,854,775,808"
        );
        assert_eq!(
            Num::uint(u64::MAX).grouped().format().as_str(),
            "18,446,744,073,709,551,615"
        );
        assert_eq!(Num::fixed(f64::NAN, 2).format().as_str(), "--");
        assert_eq!(Num::fixed(f64::INFINITY, 2).format().as_str(), "--");
        assert_eq!(Num::fixed(f64::NEG_INFINITY, 2).format().as_str(), "--");
        assert_eq!(Num::fixed(1e30, 2).format().as_str(), "--");

        // Every byte produced by every constructor belongs to `kui_text::ALPHABET`.
        let samples = [
            Num::fixed(187.42, 2),
            Num::fixed(-1_234_567.89, 2).grouped(),
            Num::signed_percent(0.42, 2),
            Num::signed_percent(-12.5, 1),
            Num::int(i64::MIN).grouped(),
            Num::uint(u64::MAX).grouped(),
            Num::fixed(f64::NAN, 2),
            Num::fixed(f64::INFINITY, 2),
        ];
        for sample in samples {
            let buf = sample.format();
            for &b in buf.as_bytes() {
                assert!(
                    kui_text::ALPHABET.contains(&b),
                    "byte {:?} in {:?} must be in kui_text::ALPHABET",
                    b as char,
                    buf.as_str()
                );
            }
        }
    }

    #[test]
    fn num_buf_equality_and_from_ascii_support_memo_backdating() {
        let a = Num::fixed(187.4201, 2).format();
        let b = Num::fixed(187.4249, 2).format();
        let c = Num::fixed(187.43, 2).format();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(Num::from(a).format(), a);
        assert_eq!(NumBuf::from_ascii(b"(12.34)").unwrap().as_str(), "(12.34)");
        assert!(NumBuf::from_ascii(&[b'0'; MAX_NUM_BYTES + 1]).is_none());
        assert!(NumBuf::from_ascii("€10".as_bytes()).is_none());
    }
}
