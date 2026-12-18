//! Zero-allocation numeric formatting ([`Num`], [`NumBuf`]) for
//! [`PaintCx::numeric`](crate::phase::PaintCx::numeric) and
//! [`MeasureCx::numeric`](crate::phase::MeasureCx::numeric).
//!
//! Every formatted output consists strictly of ASCII bytes from `kui-text`'s
//! numeric alphabet (`0-9 . , - + % : ( )` and space) inside a fixed-capacity
//! inline [`NumBuf`]: `Copy`, `PartialEq`, `Eq`, and `Hash`, so apps can store
//! it directly inside a [`Memo`](crate::phase::Memo) to backdate sub-precision
//! ticks before Measure or Paint ever run.
//!
//! [`Fixed`] is the one exact decimal for every price in KUI: an `i64` and a
//! count of decimals, formatted by [`Num::scaled`] with no `f64` on the way.
//! It lives in `kui-locale`, below the core, and is re-exported here with
//! [`MAX_SCALE`], so every path that named them here still does.
//! [`Steps`] is a tick schedule over it (a value moves by 0.05 below 3.00 and
//! by 0.10 from 3.00), snapped and stepped in integer arithmetic.

use std::cmp::Ordering;
use std::fmt;

pub use kui_locale::{Fixed, MAX_SCALE};

/// Maximum byte length of a formatted [`NumBuf`]: comfortably holds any `i64`
/// or `u64` with thousands grouping (26 bytes) or a 15-digit grouped fixed-point
/// number with sign, 9 decimals, and suffix.
pub const MAX_NUM_BYTES: usize = 48;

/// Maximum decimal places formatted by [`Num::fixed`] and its siblings.
const MAX_DECIMALS: u8 = 9;

/// Powers of ten up to `10^MAX_SCALE`, as `u64` and `u128` (the float path
/// reads only the first `MAX_DECIMALS + 1`), and up to `10^MAX_DECIMALS` as
/// `f64`.
const POW10_U64: [u64; MAX_SCALE as usize + 1] = pow10_u64();
const POW10_U128: [u128; MAX_SCALE as usize + 1] = {
    let mut out = [0_u128; MAX_SCALE as usize + 1];
    let mut i = 0;
    while i < out.len() {
        out[i] = POW10_U64[i] as u128;
        i += 1;
    }
    out
};

const fn pow10_u64() -> [u64; MAX_SCALE as usize + 1] {
    let mut out = [1_u64; MAX_SCALE as usize + 1];
    let mut i = 1;
    while i < out.len() {
        out[i] = out[i - 1] * 10;
        i += 1;
    }
    out
}
/// Two-digit ASCII lookup table (`"00"`..`"99"`) for emitting pairs of decimal
/// digits per division on the `u64` fast path.
const TWO_DIGITS: &[u8; 200] = b"\
00010203040506070809\
10111213141516171819\
20212223242526272829\
30313233343536373839\
40414243444546474849\
50515253545556575859\
60616263646566676869\
70717273747576777879\
80818283848586878889\
90919293949596979899";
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
    Scaled(Fixed),
    Wide { value: Halves, scale: u8 },
    Int(i64),
    Uint(u64),
    Preformatted(NumBuf),
}

/// An `i128` kept as two 64-bit halves: an `i128` field would raise
/// [`Num`]'s alignment to 16 and its size with it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Halves {
    lo: u64,
    hi: u64,
}

impl Halves {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "each half keeps its own 64 bits"
    )]
    const fn new(value: i128) -> Self {
        let bits = value.cast_unsigned();
        Self {
            lo: bits as u64,
            hi: (bits >> 64) as u64,
        }
    }

    const fn get(self) -> i128 {
        (((self.hi as u128) << 64) | self.lo as u128).cast_signed()
    }
}

impl fmt::Debug for Halves {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.get(), f)
    }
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
    ///
    /// For an `f64` only. An exact decimal ([`Fixed`], every price) formats
    /// through [`Self::scaled`] (or `Num::from(fixed)`): its own digits, no
    /// `f64`. `Num::fixed(raw as f64, scale)` is not that: it prints `raw`
    /// with `scale` zero decimals, `10^scale` times the price.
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

    /// An exact decimal: `value`'s digits with exactly `value.scale`
    /// decimals, no `f64` on the way (`Fixed { raw: 31_005, scale: 3 }` is
    /// `"31.005"`). Composes with [`Self::grouped`], [`Self::with_sign`] and
    /// [`Self::with_percent`]. A scale past [`MAX_SCALE`] formats as `"--"`.
    #[inline]
    #[must_use]
    pub const fn scaled(value: Fixed) -> Self {
        Self {
            kind: Kind::Scaled(value),
            plus: false,
            grouped: false,
            percent: false,
        }
    }

    /// An exact decimal over the whole `i128` range: `raw`'s digits with
    /// exactly `scale` decimals (`Num::wide(-12_345, 2)` is `"-123.45"`),
    /// for a sum that may pass the `i64` range, such as a column's total.
    /// It formats through the path [`Self::scaled`] takes, and writes the
    /// same bytes for a value an `i64` holds; it composes with the same
    /// options. A scale past [`MAX_SCALE`] formats as `"--"`, and so does
    /// a figure longer than [`MAX_NUM_BYTES`]: every value fits without
    /// [`Self::grouped`], and with it every value under `10^34` does.
    #[inline]
    #[must_use]
    pub const fn wide(raw: i128, scale: u8) -> Self {
        Self {
            kind: Kind::Wide {
                value: Halves::new(raw),
                scale,
            },
            plus: false,
            grouped: false,
            percent: false,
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
                format_scaled_u64(v.unsigned_abs(), 0, sign, self.grouped, self.percent)
            }
            Kind::Scaled(Fixed { raw, scale }) => {
                if scale > MAX_SCALE {
                    return placeholder();
                }
                let sign = if raw < 0 {
                    Sign::Minus
                } else if self.plus && raw != 0 {
                    Sign::Plus
                } else {
                    Sign::None
                };
                format_scaled_u64(raw.unsigned_abs(), scale, sign, self.grouped, self.percent)
            }
            Kind::Wide { value, scale } => {
                if scale > MAX_SCALE {
                    return placeholder();
                }
                let raw = value.get();
                let sign = if raw < 0 {
                    Sign::Minus
                } else if self.plus && raw != 0 {
                    Sign::Plus
                } else {
                    Sign::None
                };
                // A value a `u64` holds takes the fast path, byte for byte
                // what `scaled` writes for it.
                let abs = raw.unsigned_abs();
                match u64::try_from(abs) {
                    Ok(abs) => format_scaled_u64(abs, scale, sign, self.grouped, self.percent),
                    Err(_) => format_scaled_u128(abs, scale, sign, self.grouped, self.percent),
                }
            }
            Kind::Uint(v) => {
                let sign = if self.plus && v != 0 {
                    Sign::Plus
                } else {
                    Sign::None
                };
                format_scaled_u64(v, 0, sign, self.grouped, self.percent)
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
                let sign = |nonzero: bool| {
                    if neg && nonzero {
                        Sign::Minus
                    } else if self.plus && nonzero {
                        Sign::Plus
                    } else {
                        Sign::None
                    }
                };
                // `scaled_f` is a whole number in `0..1e24`. Below 2^64 it
                // converts to `u64` in one instruction; only above does it
                // pay the `u128` conversion (a library call on aarch64).
                if scaled_f < TWO_POW_64 {
                    let scaled = scaled_f as u64;
                    format_scaled_u64(
                        scaled,
                        decimals,
                        sign(scaled != 0),
                        self.grouped,
                        self.percent,
                    )
                } else {
                    let scaled = scaled_f as u128;
                    format_scaled_u128(scaled, decimals, sign(true), self.grouped, self.percent)
                }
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

/// [`Num::scaled`]: the exact decimal's own digits.
impl From<Fixed> for Num {
    #[inline]
    fn from(value: Fixed) -> Self {
        Self::scaled(value)
    }
}

/// The most ranges a [`Steps`] schedule holds.
pub const MAX_STEPS: usize = 4;

/// One range of a [`Steps`] schedule: at and above `from`, values move by
/// `step`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Step {
    /// Where the range starts: its first value.
    pub from: Fixed,
    /// The distance between its values.
    pub step: Fixed,
}

/// Which way [`Steps::snap`] moves a value that is off its grid.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Snap {
    /// To the largest grid value at or below it.
    Down,
    /// To the smallest grid value at or above it.
    Up,
    /// To the closer of the two; a value halfway goes up.
    Nearest,
}

/// Why [`Steps::try_new`] refused a schedule.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum StepsError {
    /// No step.
    Empty,
    /// More than [`MAX_STEPS`] steps.
    TooMany,
    /// The steps' `from`s do not strictly ascend.
    Unsorted,
    /// A step is zero or negative.
    NotPositive,
    /// A scale passes [`MAX_SCALE`], or a value's digits pass the `i64`
    /// range at the schedule's largest scale.
    Scale,
}

impl fmt::Display for StepsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "a tick schedule needs a step",
            Self::TooMany => "a tick schedule holds at most 4 steps",
            Self::Unsorted => "a tick schedule's steps must start at ascending values",
            Self::NotPositive => "a tick schedule's steps must be positive",
            Self::Scale => "a tick schedule's values must fit 18 decimals and an i64",
        })
    }
}

impl std::error::Error for StepsError {}

/// A tick schedule: the values a price may take, as up to [`MAX_STEPS`]
/// ranges of [`Step`]s. `Copy`, inline, and exact: every operation is
/// integer arithmetic, never `f64`.
///
/// **The grid.** Range `i` holds `from + k × step` for every whole `k` from
/// 0, below the next range's `from`. The first range also runs down, below
/// its `from`, on the same grid, so every value lies in a range.
/// [`Self::uniform`] is one range from zero: every multiple of its step.
///
/// **Across a boundary** a move goes to the next grid value, so stepping up
/// uses the step at the current value and stepping down the step of the
/// range it lands in: with 0.05 below 3.00 and 0.10 from 3.00, 2.95 up is
/// 3.00, 3.00 down is 2.95, 3.00 up is 3.10 and 3.10 down is 3.00.
///
/// A result carries the larger of the value's scale and the schedule's (3
/// snapped to a 0.05 grid is 3.00). The schedule's scale is the fewest
/// decimals that write its values, not the scale they were given in: on
/// `Steps::uniform(Fixed::new(10, 2))`, a 0.10 grid, the schedule's scale is
/// 1, so 3 snaps to 3.0 (`Fixed { raw: 30, scale: 1 }`), not 3.00. A display
/// that shows a fixed number of decimals rescales the result
/// ([`Fixed::rescale`]). A result that an `i64` does not hold at its scale
/// drops its trailing zeros (the same number in fewer decimals, the value's
/// own scale first); a snap or move whose result no `i64` holds at any scale
/// returns the value as it is, never another number. A value whose scale
/// passes [`MAX_SCALE`] is returned as it is, and is never on a step. Two
/// schedules of the same grid compare equal, whatever scales they were
/// written in.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Steps {
    /// Each range's first value, at `scale`, ascending.
    from: [i64; MAX_STEPS],
    /// Each range's step, at `scale`, positive.
    step: [i64; MAX_STEPS],
    len: u8,
    /// The fewest decimals that write every `from` and `step` exactly.
    scale: u8,
}

impl Steps {
    /// One range from zero: every multiple of `step`.
    ///
    /// # Panics
    ///
    /// When `step` is zero or negative, or its scale passes [`MAX_SCALE`]
    /// (at compile time in a `const`). A schedule from data goes through
    /// [`Self::try_new`].
    #[must_use]
    pub const fn uniform(step: Fixed) -> Self {
        assert!(step.raw > 0, "a uniform step must be positive");
        assert!(
            step.scale <= MAX_SCALE,
            "a uniform step has at most 18 decimals"
        );
        let mut steps = Self {
            from: [0; MAX_STEPS],
            step: [0; MAX_STEPS],
            len: 1,
            scale: step.scale,
        };
        steps.step[0] = step.raw;
        steps.canonical()
    }

    /// A schedule of `steps`, at ascending `from`s.
    ///
    /// # Errors
    ///
    /// When `steps` is empty or holds more than [`MAX_STEPS`], when its
    /// `from`s do not strictly ascend, when a step is zero or negative, or
    /// when a value does not fit [`MAX_SCALE`] decimals and an `i64` at the
    /// schedule's largest scale.
    pub fn try_new(steps: &[Step]) -> Result<Self, StepsError> {
        if steps.is_empty() {
            return Err(StepsError::Empty);
        }
        if steps.len() > MAX_STEPS {
            return Err(StepsError::TooMany);
        }
        if steps.iter().any(|s| s.step.raw <= 0) {
            return Err(StepsError::NotPositive);
        }
        let scale = steps
            .iter()
            .map(|s| s.from.scale.max(s.step.scale))
            .max()
            .unwrap_or(0);
        if scale > MAX_SCALE {
            return Err(StepsError::Scale);
        }
        let mut out = Self {
            from: [0; MAX_STEPS],
            step: [0; MAX_STEPS],
            len: 0,
            scale,
        };
        for (i, s) in steps.iter().enumerate() {
            let from = s.from.rescale(scale).ok_or(StepsError::Scale)?.raw;
            let step = s.step.rescale(scale).ok_or(StepsError::Scale)?.raw;
            if i > 0 && from <= out.from[i - 1] {
                return Err(StepsError::Unsorted);
            }
            out.from[i] = from;
            out.step[i] = step;
            out.len += 1;
        }
        Ok(out.canonical())
    }

    /// The same grid at the fewest decimals that write it, so equal grids
    /// compare equal.
    const fn canonical(mut self) -> Self {
        while self.scale > 0 {
            let mut i = 0;
            while i < self.len as usize {
                if self.from[i] % 10 != 0 || self.step[i] % 10 != 0 {
                    return self;
                }
                i += 1;
            }
            let mut i = 0;
            while i < self.len as usize {
                self.from[i] /= 10;
                self.step[i] /= 10;
                i += 1;
            }
            self.scale -= 1;
        }
        self
    }

    /// `v` moved onto the grid, `dir` deciding a value that is off it. A snap
    /// whose result no `i64` holds returns `v` as it is, off the grid
    /// ([`Self::on_step`] says so).
    #[must_use]
    pub fn snap(&self, v: Fixed, dir: Snap) -> Fixed {
        let Some((grid, x, scale)) = self.grid(v) else {
            return v;
        };
        let snapped = match dir {
            Snap::Down => grid.down(x),
            Snap::Up => grid.up(x),
            Snap::Nearest => {
                let (down, up) = (grid.down(x), grid.up(x));
                if x - down < up - x { down } else { up }
            }
        };
        narrow(snapped, scale, v.scale).unwrap_or(v)
    }

    /// `n` grid values up from `v` (`n > 0`) or down (`n < 0`); `v` as it
    /// is for `n == 0`, and for a move whose result no `i64` holds. A value
    /// off the grid takes its first move to the grid value beside it, so a
    /// tick up from 2.97 on a 0.05 grid is 3.00.
    #[must_use]
    pub fn next(&self, v: Fixed, n: i32) -> Fixed {
        let Some((grid, x, scale)) = self.grid(v) else {
            return v;
        };
        let moved = match n.cmp(&0) {
            Ordering::Equal => return v,
            Ordering::Greater => grid.up_n(x, n.unsigned_abs()),
            Ordering::Less => grid.down_n(x, n.unsigned_abs()),
        };
        narrow(moved, scale, v.scale).unwrap_or(v)
    }

    /// Whether `v` is a grid value.
    #[must_use]
    pub fn on_step(&self, v: Fixed) -> bool {
        self.grid(v).is_some_and(|(grid, x, _)| grid.down(x) == x)
    }

    /// The grid and `v` at their common scale, and that scale; `None` when
    /// `v` is no number.
    fn grid(&self, v: Fixed) -> Option<(Grid, i128, u8)> {
        if v.scale > MAX_SCALE {
            return None;
        }
        let scale = v.scale.max(self.scale);
        let x = i128::from(v.raw) * POW10_U128[usize::from(scale - v.scale)].cast_signed();
        let k = POW10_U128[usize::from(scale - self.scale)].cast_signed();
        let len = usize::from(self.len);
        let mut grid = Grid {
            from: [0; MAX_STEPS],
            step: [0; MAX_STEPS],
            len,
        };
        for i in 0..len {
            // At most 9.3e18 × 1e18: inside i128 by an order of magnitude.
            grid.from[i] = i128::from(self.from[i]) * k;
            grid.step[i] = i128::from(self.step[i]) * k;
        }
        Some((grid, x, scale))
    }
}

/// A [`Steps`] schedule at one working scale, in `i128`, so a value and its
/// grid never overflow on the way.
struct Grid {
    from: [i128; MAX_STEPS],
    step: [i128; MAX_STEPS],
    len: usize,
}

impl Grid {
    /// The range `x` lies in: the last whose `from` is at or below it, or the
    /// first.
    fn range(&self, x: i128) -> usize {
        let mut i = 0;
        while i + 1 < self.len && self.from[i + 1] <= x {
            i += 1;
        }
        i
    }

    /// Where range `i` ends: the next range's `from`.
    fn end(&self, i: usize) -> Option<i128> {
        (i + 1 < self.len).then(|| self.from[i + 1])
    }

    /// The largest grid value at or below `x`.
    fn down(&self, x: i128) -> i128 {
        let i = self.range(x);
        let (from, step) = (self.from[i], self.step[i]);
        from + (x - from).div_euclid(step) * step
    }

    /// The smallest grid value at or above `x`: in its range, or the next
    /// range's first.
    fn up(&self, x: i128) -> i128 {
        let i = self.range(x);
        let (from, step) = (self.from[i], self.step[i]);
        let up = from + ceil_div(x - from, step) * step;
        match self.end(i) {
            Some(end) if up >= end => end,
            _ => up,
        }
    }

    /// The smallest grid value above `x`.
    fn succ(&self, x: i128) -> i128 {
        let i = self.range(x);
        let (from, step) = (self.from[i], self.step[i]);
        let next = from + ((x - from).div_euclid(step) + 1) * step;
        match self.end(i) {
            Some(end) if next >= end => end,
            _ => next,
        }
    }

    /// The largest grid value below `x`: in its range, or, from a range's
    /// first value, the previous range's last.
    fn pred(&self, x: i128) -> i128 {
        let i = self.range(x);
        let (from, step) = (self.from[i], self.step[i]);
        if i > 0 && x == from {
            let (from, step) = (self.from[i - 1], self.step[i - 1]);
            return from + (ceil_div(x - from, step) - 1) * step;
        }
        from + (ceil_div(x - from, step) - 1) * step
    }

    /// `n` grid values up from `x` (`n >= 1`), a range at a time.
    fn up_n(&self, x: i128, n: u32) -> i128 {
        let mut x = self.succ(x);
        let mut n = i128::from(n) - 1;
        while n > 0 {
            // `x` is a grid value of its range.
            let i = self.range(x);
            let step = self.step[i];
            let Some(end) = self.end(i) else {
                return x.saturating_add(n.saturating_mul(step));
            };
            // The grid values above `x` in its range.
            let left = ceil_div(end - x, step) - 1;
            if n <= left {
                return x + n * step;
            }
            n -= left + 1;
            x = end;
        }
        x
    }

    /// `n` grid values down from `x` (`n >= 1`), a range at a time.
    fn down_n(&self, x: i128, n: u32) -> i128 {
        let mut x = self.pred(x);
        let mut n = i128::from(n) - 1;
        while n > 0 {
            // `x` is a grid value of its range.
            let i = self.range(x);
            let (from, step) = (self.from[i], self.step[i]);
            if i == 0 {
                return x.saturating_sub(n.saturating_mul(step));
            }
            // The grid values below `x` in its range, its `from` the last.
            let left = (x - from) / step;
            if n <= left {
                return x - n * step;
            }
            n -= left + 1;
            x = self.pred(from);
        }
        x
    }
}

/// `a / b` rounded up, for `b > 0`.
fn ceil_div(a: i128, b: i128) -> i128 {
    -(-a).div_euclid(b)
}

/// `raw` at `scale` as a [`Fixed`]. A number an `i64` does not hold at
/// `scale` drops its trailing zeros: down to `keep` (the value's own scale)
/// first, so a value on the grid comes back as itself (`1e17` snapped to a
/// 0.05 grid is `1e17`, not 9.2e16 at two decimals), then further while it
/// still does not fit; `None` for one that never fits. (Saturating it at
/// the `i64` range would give another number, smaller than the value at a
/// scale above the value's own: a tick up that lands below.)
fn narrow(mut raw: i128, mut scale: u8, keep: u8) -> Option<Fixed> {
    if let Ok(raw) = i64::try_from(raw) {
        return Some(Fixed { raw, scale });
    }
    while scale > keep && raw % 10 == 0 {
        raw /= 10;
        scale -= 1;
    }
    loop {
        if let Ok(raw) = i64::try_from(raw) {
            return Some(Fixed { raw, scale });
        }
        if scale == 0 || raw % 10 != 0 {
            return None;
        }
        raw /= 10;
        scale -= 1;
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

/// 2^64: the first `f64` a `u64` does not hold.
const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;

/// Format `scaled = |value| * 10^decimals` into a [`NumBuf`] without
/// allocating: the path for every `scaled` a `u64` holds (all practical
/// values), emitting two digits per step from [`TWO_DIGITS`] (and three
/// digits per comma group when `grouped`), so aarch64 pays no per-digit
/// `u128` division library call. [`format_scaled_u128`] takes the rest.
fn format_scaled_u64(
    scaled: u64,
    decimals: u8,
    sign: Sign,
    grouped: bool,
    percent: bool,
) -> NumBuf {
    let (mut int_part, mut frac_part) = if decimals == 0 {
        (scaled, 0)
    } else {
        let scale = POW10_U64[usize::from(decimals)];
        (scaled / scale, scaled % scale)
    };

    // Build right-to-left in a scratch array, then copy forward into `NumBuf`.
    let mut rev = [0_u8; MAX_NUM_BYTES];
    let mut pos = MAX_NUM_BYTES;

    if percent {
        pos -= 1;
        rev[pos] = b'%';
    }
    if decimals > 0 {
        let mut rem = decimals;
        while rem >= 2 {
            let pair = ((frac_part % 100) as usize) * 2;
            frac_part /= 100;
            pos -= 2;
            rev[pos] = TWO_DIGITS[pair];
            rev[pos + 1] = TWO_DIGITS[pair + 1];
            rem -= 2;
        }
        if rem == 1 {
            pos -= 1;
            rev[pos] = b'0' + (frac_part % 10) as u8;
        }
        pos -= 1;
        rev[pos] = b'.';
    }
    if int_part == 0 {
        pos -= 1;
        rev[pos] = b'0';
    } else if !grouped {
        while int_part >= 100 {
            let pair = ((int_part % 100) as usize) * 2;
            int_part /= 100;
            pos -= 2;
            rev[pos] = TWO_DIGITS[pair];
            rev[pos + 1] = TWO_DIGITS[pair + 1];
        }
        if int_part >= 10 {
            let pair = (int_part as usize) * 2;
            pos -= 2;
            rev[pos] = TWO_DIGITS[pair];
            rev[pos + 1] = TWO_DIGITS[pair + 1];
        } else {
            pos -= 1;
            rev[pos] = b'0' + int_part as u8;
        }
    } else {
        while int_part >= 1_000 {
            let chunk = (int_part % 1_000) as usize;
            int_part /= 1_000;
            let lo = (chunk % 100) * 2;
            pos -= 4;
            rev[pos] = b',';
            rev[pos + 1] = b'0' + (chunk / 100) as u8;
            rev[pos + 2] = TWO_DIGITS[lo];
            rev[pos + 3] = TWO_DIGITS[lo + 1];
        }
        if int_part >= 100 {
            let chunk = int_part as usize;
            let lo = (chunk % 100) * 2;
            pos -= 3;
            rev[pos] = b'0' + (chunk / 100) as u8;
            rev[pos + 1] = TWO_DIGITS[lo];
            rev[pos + 2] = TWO_DIGITS[lo + 1];
        } else if int_part >= 10 {
            let pair = (int_part as usize) * 2;
            pos -= 2;
            rev[pos] = TWO_DIGITS[pair];
            rev[pos + 1] = TWO_DIGITS[pair + 1];
        } else {
            pos -= 1;
            rev[pos] = b'0' + int_part as u8;
        }
    }
    match sign {
        Sign::None => {}
        Sign::Minus => {
            pos -= 1;
            rev[pos] = b'-';
        }
        Sign::Plus => {
            pos -= 1;
            rev[pos] = b'+';
        }
    }

    let len = MAX_NUM_BYTES - pos;
    let mut bytes = [0_u8; MAX_NUM_BYTES];
    bytes[..len].copy_from_slice(&rev[pos..]);
    NumBuf {
        bytes,
        len: len as u8,
    }
}

/// The scratch [`format_scaled_u128`] builds in: room for any `u128` (at
/// most 39 digits, a value under `10^MAX_SCALE` included with its zeros)
/// grouped (12 separators), with a sign, a point and a `%`. What passes
/// [`MAX_NUM_BYTES`] is written as the placeholder.
const WIDE_SCRATCH: usize = 64;
const _: () = assert!(39 + 12 + 3 <= WIDE_SCRATCH && MAX_SCALE < 39);

/// Cold `u128` fallback of [`format_scaled_u64`] for `scaled > u64::MAX`,
/// one digit per step (the tests' reference too). A figure longer than
/// [`MAX_NUM_BYTES`] (only a grouped one of `10^34` or more can be) is the
/// placeholder.
#[cold]
#[inline(never)]
fn format_scaled_u128(
    scaled: u128,
    decimals: u8,
    sign: Sign,
    grouped: bool,
    percent: bool,
) -> NumBuf {
    let scale = POW10_U128[usize::from(decimals)];
    let mut int_part = scaled / scale;
    let mut frac_part = scaled % scale;

    // Build right-to-left in a scratch array, then copy forward into `NumBuf`.
    let mut rev = [0_u8; WIDE_SCRATCH];
    let mut pos = WIDE_SCRATCH;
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

    let len = WIDE_SCRATCH - pos;
    if len > MAX_NUM_BYTES {
        return placeholder();
    }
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

    /// Test 36 (`mark_codes_agree`): kui-text's numeric table and
    /// kui-locale's figure bodies write each mark as the same code, so a
    /// body's marks place from the table. kui-text may not depend on
    /// kui-locale: its list is a mirror, held equal here.
    #[test]
    fn mark_codes_agree() {
        use kui_locale::codes;
        for (code, mark) in kui_text::NUMERIC_MARKS {
            assert_eq!(codes::of(mark), Some(code), "{mark:?}");
            assert_eq!(codes::mark(code), Some(mark), "{code:#x}");
        }
        // Every code a body may hold past the alphabet is a table mark,
        // and no other byte past ASCII is a code.
        for byte in 0x80..=u8::MAX {
            let table = kui_text::NUMERIC_CODES.contains(&byte);
            assert_eq!(codes::mark(byte).is_some(), table, "{byte:#x}");
        }
        for byte in 0..0x80_u8 {
            if let Some(mark) = codes::mark(byte) {
                assert!(kui_text::NUMERIC_CODES.contains(&byte), "{mark:?}");
            }
        }
    }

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

    #[test]
    fn u64_fast_path_matches_u128_reference_across_edge_cases() {
        let u64_samples: &[u64] = &[
            0,
            1,
            7,
            9,
            10,
            19,
            42,
            99,
            100,
            105,
            999,
            1_000,
            1_001,
            9_999,
            10_000,
            12_345,
            99_999,
            100_000,
            999_999,
            1_000_000,
            12_345_678,
            123_456_789,
            1_234_567_890,
            9_999_999_999,
            i64::MAX as u64,
            u64::MAX - 1,
            u64::MAX,
        ];
        for &v in u64_samples {
            for decimals in 0..=MAX_SCALE {
                for sign in [Sign::None, Sign::Minus, Sign::Plus] {
                    for grouped in [false, true] {
                        for percent in [false, true] {
                            let fast = format_scaled_u64(v, decimals, sign, grouped, percent);
                            let reference =
                                format_scaled_u128(u128::from(v), decimals, sign, grouped, percent);
                            assert_eq!(
                                fast.as_bytes(),
                                reference.as_bytes(),
                                "mismatch for v={v} decimals={decimals} grouped={grouped} percent={percent}: fast={:?} ref={:?}",
                                fast.as_str(),
                                reference.as_str()
                            );
                        }
                    }
                }
            }
        }

        // Cover every single entry `00..=99` of `TWO_DIGITS` in ungrouped integer,
        // grouped integer, and fractional positions.
        for pair in 0..=99_u64 {
            for (v, decimals, grouped) in [
                (100 + pair, 0, false),
                (1_000 + pair, 0, true),
                (pair, 2, false),
            ] {
                let fast = format_scaled_u64(v, decimals, Sign::None, grouped, false);
                let reference =
                    format_scaled_u128(u128::from(v), decimals, Sign::None, grouped, false);
                assert_eq!(
                    fast.as_bytes(),
                    reference.as_bytes(),
                    "TWO_DIGITS mismatch for pair={pair:02} v={v} decimals={decimals} grouped={grouped}"
                );
            }
        }

        // > u64::MAX boundary takes the cold u128 fallback and formats cleanly.
        let just_over = u128::from(u64::MAX) + 1;
        assert_eq!(
            format_scaled_u128(just_over, 0, Sign::None, false, false).as_str(),
            "18446744073709551616"
        );
        assert_eq!(
            format_scaled_u128(just_over, 2, Sign::Minus, true, true).as_str(),
            "-184,467,440,737,095,516.16%"
        );
        let huge = 999_999_999_999_999_999_999_999_u128;
        assert_eq!(
            format_scaled_u128(huge, 4, Sign::Plus, true, false).as_str(),
            "+99,999,999,999,999,999,999.9999"
        );
    }

    /// The float path's split at 2^64: the largest `f64` below it takes the
    /// `u64` path, 2^64 itself and above take `u128`, and both agree with
    /// the reference.
    #[test]
    fn the_float_path_splits_at_two_to_the_64() {
        let below = f64::from_bits(TWO_POW_64.to_bits() - 1);
        assert_eq!(
            Num::fixed(below, 0).format().as_str(),
            "18446744073709549568"
        );
        assert_eq!(
            Num::fixed(TWO_POW_64, 0).format().as_str(),
            "18446744073709551616"
        );
        assert_eq!(
            Num::fixed(-TWO_POW_64, 0).grouped().format().as_str(),
            "-18,446,744,073,709,551,616"
        );
        assert_eq!(
            Num::signed(TWO_POW_64 / 100.0, 2).format().as_str(),
            "+184467440737095516.16"
        );
        assert_eq!(Num::int(i64::MIN).format().as_str(), "-9223372036854775808");
        assert_eq!(
            Num::uint(u64::MAX).grouped().format().as_str(),
            "18,446,744,073,709,551,615"
        );
    }

    /// A seeded sweep of the `u64` path against the `u128` reference: 100k
    /// values from an LCG, each shifted right by 0 to 63 bits so every digit
    /// count comes up, under options drawn from the same stream.
    #[test]
    fn u64_fast_path_matches_u128_reference_on_a_seeded_sweep() {
        let mut state = 0x853c_49e6_748f_ea9b_u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state
        };
        for i in 0..100_000_u64 {
            let v = next() >> (i % 64);
            let opts = next() >> 32;
            let decimals = (opts % u64::from(MAX_SCALE + 1)) as u8;
            let sign = [Sign::None, Sign::Minus, Sign::Plus][((opts >> 8) % 3) as usize];
            let (grouped, percent) = (opts >> 12 & 1 == 1, opts >> 13 & 1 == 1);
            let fast = format_scaled_u64(v, decimals, sign, grouped, percent);
            let reference = format_scaled_u128(u128::from(v), decimals, sign, grouped, percent);
            assert_eq!(
                fast.as_bytes(),
                reference.as_bytes(),
                "v={v} decimals={decimals} grouped={grouped} percent={percent}"
            );
        }
    }

    const fn fx(raw: i64, scale: u8) -> Fixed {
        Fixed::new(raw, scale)
    }

    /// `Num::scaled` writes a `Fixed`'s own digits, byte for byte, with the
    /// options `Num`'s other forms take.
    #[test]
    fn scaled_formats_exact_digits() {
        let cases: &[(Num, &str)] = &[
            (Num::scaled(fx(295, 2)), "2.95"),
            (Num::scaled(fx(-295, 2)), "-2.95"),
            (Num::scaled(fx(-5, 2)), "-0.05"),
            (Num::scaled(fx(0, 2)), "0.00"),
            (Num::scaled(fx(0, 2)).with_sign(), "0.00"),
            (Num::scaled(fx(5, 2)).with_sign(), "+0.05"),
            (Num::scaled(fx(31_005, 3)), "31.005"),
            (Num::scaled(fx(42, 0)), "42"),
            (Num::scaled(fx(123_456_789, 2)).grouped(), "1,234,567.89"),
            (Num::scaled(fx(-123_456_789, 2)).grouped(), "-1,234,567.89"),
            (Num::scaled(fx(1_250, 3)).with_percent(), "1.250%"),
            (Num::scaled(fx(i64::MAX, 18)), "9.223372036854775807"),
            (Num::scaled(fx(i64::MIN, 18)), "-9.223372036854775808"),
            (Num::scaled(fx(1, 18)), "0.000000000000000001"),
            (
                Num::scaled(fx(i64::MIN, 0)).grouped(),
                "-9,223,372,036,854,775,808",
            ),
            (Num::scaled(fx(1, 19)), "--"),
            (Num::scaled(fx(1, u8::MAX)), "--"),
        ];
        for &(num, want) in cases {
            assert_eq!(num.format().as_str(), want, "{num:?}");
        }
        assert_eq!(fx(-1_005, 2).to_string(), "-10.05");
    }

    /// Digits an `f64` cannot hold come out as written: the broken copy that
    /// formats through `f64` loses them (`9007199254740993` is `2^53 + 1`).
    #[test]
    fn scaled_keeps_digits_an_f64_drops() {
        assert_eq!(
            Num::scaled(fx(9_007_199_254_740_993, 2)).format().as_str(),
            "90071992547409.93"
        );
        assert_eq!(
            Num::scaled(fx(123_456_789_012_345_678, 9))
                .format()
                .as_str(),
            "123456789.012345678"
        );
        assert_eq!(Num::scaled(fx(29, 2)).format().as_str(), "0.29");
    }

    /// The options schedule: 0.05 below 3.00 and 0.10 from 3.00.
    fn options() -> Steps {
        Steps::try_new(&[
            Step {
                from: fx(0, 2),
                step: fx(5, 2),
            },
            Step {
                from: fx(300, 2),
                step: fx(10, 2),
            },
        ])
        .expect("valid")
    }

    #[test]
    fn steps_cross_a_boundary_both_ways() {
        let s = options();
        assert_eq!(s.next(fx(295, 2), 1), fx(300, 2), "2.95 up");
        assert_eq!(s.next(fx(300, 2), -1), fx(295, 2), "3.00 down");
        assert_eq!(s.next(fx(300, 2), 1), fx(310, 2), "3.00 up");
        assert_eq!(s.next(fx(310, 2), -1), fx(300, 2), "3.10 down");
        // Shift x5 across the boundary, both ways.
        assert_eq!(s.next(fx(285, 2), 5), fx(320, 2));
        assert_eq!(s.next(fx(320, 2), -5), fx(285, 2));
        assert_eq!(s.next(fx(300, 2), 0), fx(300, 2));
        // A value with fewer decimals moves at the schedule's scale.
        assert_eq!(s.next(fx(3, 0), 1), fx(310, 2));
        assert_eq!(s.next(fx(3, 0), -1), fx(295, 2));
        // A value with more decimals keeps them.
        assert_eq!(s.next(fx(2_950, 3), 1), fx(3_000, 3));
    }

    #[test]
    fn snap_in_each_direction() {
        let s = options();
        assert_eq!(s.snap(fx(297, 2), Snap::Down), fx(295, 2));
        assert_eq!(s.snap(fx(297, 2), Snap::Up), fx(300, 2));
        assert_eq!(s.snap(fx(297, 2), Snap::Nearest), fx(295, 2));
        assert_eq!(s.snap(fx(298, 2), Snap::Nearest), fx(300, 2));
        assert_eq!(
            s.snap(fx(2_975, 3), Snap::Nearest),
            fx(3_000, 3),
            "a tie goes up"
        );
        assert_eq!(s.snap(fx(304, 2), Snap::Down), fx(300, 2));
        assert_eq!(s.snap(fx(304, 2), Snap::Up), fx(310, 2));
        assert_eq!(s.snap(fx(304, 2), Snap::Nearest), fx(300, 2));
        assert_eq!(
            s.snap(fx(305, 2), Snap::Nearest),
            fx(310, 2),
            "a tie goes up"
        );
        // Grid values stay where they are, whichever way: 3.30 is where an
        // f64 copy floors to 3.20 ((3.3 - 3.0) / 0.1 = 2.9999999999999982).
        for v in [fx(295, 2), fx(300, 2), fx(330, 2), fx(1_000, 2)] {
            for dir in [Snap::Down, Snap::Up, Snap::Nearest] {
                assert_eq!(s.snap(v, dir), v, "{v} {dir:?}");
            }
            assert!(s.on_step(v), "{v}");
        }
        assert!(!s.on_step(fx(297, 2)));
        assert!(!s.on_step(fx(305, 2)));
        // A tick up from off the grid goes to the grid value above.
        assert_eq!(s.next(fx(297, 2), 1), fx(300, 2));
        assert_eq!(s.next(fx(297, 2), -1), fx(295, 2));
    }

    /// One step, then three, with a range start that is off the range
    /// below's grid: the next value up from the last of a range is the next
    /// range's start.
    #[test]
    fn one_and_three_step_schedules() {
        let cent = Steps::uniform(fx(1, 2));
        assert_eq!(cent.next(fx(-1, 2), 1), fx(0, 2));
        assert_eq!(
            cent.next(fx(0, 2), -3),
            fx(-3, 2),
            "the first range runs down"
        );
        assert_eq!(cent.snap(fx(-15, 3), Snap::Down), fx(-20, 3));
        assert_eq!(cent.snap(fx(-15, 3), Snap::Up), fx(-10, 3));
        assert_eq!(
            Steps::uniform(fx(5, 2)),
            Steps::uniform(fx(50, 3)),
            "one grid"
        );
        let three = Steps::try_new(&[
            Step {
                from: fx(0, 0),
                step: fx(3, 2),
            },
            Step {
                from: fx(1, 0),
                step: fx(5, 2),
            },
            Step {
                from: fx(2, 0),
                step: fx(25, 2),
            },
        ])
        .expect("valid");
        assert_eq!(
            three.next(fx(99, 2), 1),
            fx(100, 2),
            "0.99 + 0.03 passes 1.00"
        );
        assert_eq!(three.next(fx(100, 2), -1), fx(99, 2));
        assert_eq!(three.snap(fx(995, 3), Snap::Up), fx(1_000, 3));
        assert_eq!(three.snap(fx(995, 3), Snap::Nearest), fx(1_000, 3));
        assert_eq!(three.next(fx(195, 2), 1), fx(200, 2));
        assert_eq!(three.next(fx(200, 2), 1), fx(225, 2));
        assert_eq!(three.next(fx(225, 2), -2), fx(195, 2));
        // Across all three ranges in one call, and back.
        assert_eq!(three.next(fx(96, 2), 24), fx(250, 2));
        assert_eq!(three.next(fx(250, 2), -24), fx(96, 2));
        assert!(!three.on_step(fx(101, 2)));
        assert!(three.on_step(fx(105, 2)));
    }

    #[test]
    fn try_new_refuses_bad_schedules() {
        let step = |from, step| Step {
            from: fx(from, 2),
            step: fx(step, 2),
        };
        assert_eq!(Steps::try_new(&[]), Err(StepsError::Empty));
        assert_eq!(
            Steps::try_new(&[step(0, 1), step(1, 1), step(2, 1), step(3, 1), step(4, 1)]),
            Err(StepsError::TooMany)
        );
        assert_eq!(
            Steps::try_new(&[step(300, 10), step(0, 5)]),
            Err(StepsError::Unsorted)
        );
        assert_eq!(
            Steps::try_new(&[step(0, 5), step(0, 10)]),
            Err(StepsError::Unsorted)
        );
        assert_eq!(Steps::try_new(&[step(0, 0)]), Err(StepsError::NotPositive));
        assert_eq!(Steps::try_new(&[step(0, -5)]), Err(StepsError::NotPositive));
        assert_eq!(
            Steps::try_new(&[Step {
                from: fx(0, 19),
                step: fx(1, 19)
            }]),
            Err(StepsError::Scale)
        );
        assert_eq!(
            Steps::try_new(&[
                Step {
                    from: fx(i64::MAX, 0),
                    step: fx(1, 0)
                },
                Step {
                    from: fx(i64::MAX, 0),
                    step: fx(1, 18)
                },
            ]),
            Err(StepsError::Scale)
        );
        assert_eq!(
            Steps::try_new(&[step(0, 5), step(300, 10)]),
            Ok(Steps::try_new(&[
                Step {
                    from: fx(0, 0),
                    step: fx(5, 2)
                },
                Step {
                    from: fx(3, 0),
                    step: fx(1, 1)
                },
            ])
            .expect("valid")),
            "one grid, written at two scales"
        );
    }

    /// `Fixed`'s `Display` (kui-locale's) writes the bytes `Num::scaled`
    /// writes, plain and with `{:+}`, at every scale and past
    /// [`MAX_SCALE`], for the `i64` edges and a seeded sweep; `Num::from`
    /// is `Num::scaled`. Its padding and precision are kui-locale's tests.
    #[test]
    fn fixed_display_writes_num_scaled_bytes() {
        let mut values = vec![0, 1, -1, 5, -5, i64::MAX, i64::MIN, i64::MIN + 1];
        // Each digit count's edges, both signs: 10^k - 1 and 10^k.
        let mut p = 1_i64;
        for _ in 0..=MAX_SCALE {
            values.extend([p - 1, p, 1 - p, -p]);
            p = p.saturating_mul(10);
        }
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..1_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            // A spread of magnitudes, and a sign from a bit the shift does
            // not read.
            let v = (state >> (state % 64)).cast_signed();
            values.push(if state & 64 == 0 { v } else { v.wrapping_neg() });
        }
        for &raw in &values {
            for scale in (0..=MAX_SCALE + 1).chain([u8::MAX]) {
                let v = fx(raw, scale);
                assert_eq!(format!("{v}"), Num::scaled(v).format().as_str(), "{v:?}");
                assert_eq!(
                    format!("{v:+}"),
                    Num::scaled(v).with_sign().format().as_str(),
                    "{v:?}"
                );
                assert_eq!(Num::from(v), Num::scaled(v));
            }
        }
    }

    /// A move or snap whose result no `i64` holds leaves the value as it is,
    /// never another number; one that fits in fewer decimals moves; a value
    /// that is no number is left as it is.
    #[test]
    fn steps_leave_a_value_no_i64_holds_and_non_numbers() {
        let s = Steps::uniform(fx(1, 0));
        assert_eq!(s.next(fx(i64::MAX, 0), 1), fx(i64::MAX, 0));
        assert_eq!(s.next(fx(i64::MIN, 0), -1), fx(i64::MIN, 0));
        assert_eq!(s.next(fx(i64::MAX - 1, 0), 5), fx(i64::MAX - 1, 0));
        assert_eq!(s.next(fx(i64::MAX - 1, 0), 1), fx(i64::MAX, 0));
        assert_eq!(s.next(fx(0, 0), i32::MAX), fx(i64::from(i32::MAX), 0));
        assert_eq!(s.next(fx(0, 0), i32::MIN), fx(i64::from(i32::MIN), 0));
        // 3 × i64::MAX: no `i64` holds it at any scale.
        let big = Steps::uniform(fx(i64::MAX, 0));
        assert_eq!(big.next(fx(0, 18), 3), fx(0, 18));
        assert_eq!(big.next(fx(0, 18), 1), fx(i64::MAX, 0), "one step fits");
        // The largest whole value on a nickel grid: a tick either way needs
        // two decimals, which no `i64` holds at its size. Saturating would
        // give 92,233,720,368,547,758.07, a hundredth of it, both ways.
        let nickel = Steps::uniform(fx(5, 2));
        let top = fx(i64::MAX, 0);
        assert_eq!(nickel.next(top, 1), top);
        assert_eq!(nickel.next(top, -1), top);
        assert_eq!(nickel.next(fx(i64::MIN, 0), 1), fx(i64::MIN, 0));
        // A snap the same way: on a 0.03 grid, 922,337,203,685,477,580.7
        // lies between ...580.69 and ...580.72, neither held by an `i64`.
        let three = Steps::uniform(fx(3, 2));
        for dir in [Snap::Down, Snap::Up, Snap::Nearest] {
            assert_eq!(three.snap(fx(i64::MAX, 1), dir), fx(i64::MAX, 1), "{dir:?}");
        }
        // A tick that fits once its trailing zero drops still moves.
        assert_eq!(
            nickel.next(fx(i64::MAX, 2), 1),
            fx(922_337_203_685_477_581, 1)
        );
        // A number past the `i64` range at the working scale drops its
        // trailing zeros: on the grid it snaps to itself, and a snap up off
        // it lands on the grid.
        let nickel = Steps::uniform(fx(5, 2));
        let huge = fx(100_000_000_000_000_000, 0);
        assert!(nickel.on_step(huge));
        for dir in [Snap::Down, Snap::Up, Snap::Nearest] {
            assert_eq!(nickel.snap(huge, dir), huge, "{dir:?}");
        }
        let up = nickel.snap(fx(i64::MAX, 2), Snap::Up);
        assert_eq!(up, fx(922_337_203_685_477_581, 1));
        assert!(nickel.on_step(up));
        let bad = fx(5, 40);
        assert_eq!(options().snap(bad, Snap::Up), bad);
        assert_eq!(options().next(bad, 1), bad);
        assert!(!options().on_step(bad));
    }

    /// Every move agrees with a walk of single steps over a grid listed by
    /// hand, from on and off the grid, up and down.
    #[test]
    fn multi_step_moves_match_single_steps() {
        let s = Steps::try_new(&[
            Step {
                from: fx(-50, 2),
                step: fx(10, 2),
            },
            Step {
                from: fx(5, 2),
                step: fx(3, 2),
            },
            Step {
                from: fx(30, 2),
                step: fx(25, 2),
            },
        ])
        .expect("valid");
        agrees_with_single_steps(&s, -120..=150, 12);
    }

    /// From each value of `starts` (in hundredths), a move of up to `most`
    /// grid values either way equals that many single steps, and a single
    /// step lands on the next grid value, with none between.
    fn agrees_with_single_steps(s: &Steps, starts: std::ops::RangeInclusive<i64>, most: i32) {
        for start in starts {
            let v = fx(start, 2);
            let (mut up, mut down) = (v, v);
            for n in 1..=most {
                up = s.next(up, 1);
                down = s.next(down, -1);
                assert_eq!(s.next(v, n), up, "{v} up {n}");
                assert_eq!(s.next(v, -n), down, "{v} down {n}");
            }
            let up = s.next(v, 1);
            let down = s.next(v, -1);
            assert!(up.raw > v.raw && s.on_step(up), "{v} -> {up}");
            assert!(down.raw < v.raw && s.on_step(down), "{v} -> {down}");
            for w in (v.raw + 1)..up.raw {
                assert!(!s.on_step(fx(w, 2)), "{w} lies between {v} and {up}");
            }
        }
    }

    /// As many ranges as a schedule holds ([`MAX_STEPS`]): 0.01 from 0,
    /// 0.05 from 1, 0.10 from 5 and 0.25 from 10.
    fn four() -> Steps {
        let step = |from, step| Step {
            from: fx(from, 0),
            step: fx(step, 2),
        };
        Steps::try_new(&[step(0, 1), step(1, 5), step(5, 10), step(10, 25)])
            .expect("four steps: as many as a schedule holds")
    }

    /// The fourth range moves, snaps and meets the third like any other; a
    /// move crosses two boundaries, or three, in one call; and every move
    /// agrees with single steps across all four ranges.
    #[test]
    fn a_four_range_schedule_reaches_its_last_range() {
        let s = four();
        assert_eq!(s.next(fx(1_000, 2), 1), fx(1_025, 2), "10.00 up");
        assert_eq!(s.next(fx(1_000, 2), -1), fx(990, 2), "10.00 down");
        assert_eq!(s.next(fx(990, 2), 1), fx(1_000, 2), "9.90 up");
        assert_eq!(s.snap(fx(1_010, 2), Snap::Down), fx(1_000, 2));
        assert_eq!(s.snap(fx(1_010, 2), Snap::Up), fx(1_025, 2));
        assert_eq!(s.snap(fx(1_010, 2), Snap::Nearest), fx(1_000, 2));
        assert!(s.on_step(fx(1_050, 2)) && !s.on_step(fx(1_010, 2)));
        // Two boundaries: 4.95 + 0.05 is 5.00, fifty dimes to 10.00, one
        // quarter to 10.25; and back.
        assert_eq!(s.next(fx(495, 2), 52), fx(1_025, 2));
        assert_eq!(s.next(fx(1_025, 2), -52), fx(495, 2));
        // Three: 0.99 + 0.01 is 1.00, eighty nickels to 5.00, fifty dimes to
        // 10.00; and back.
        assert_eq!(s.next(fx(99, 2), 131), fx(1_000, 2));
        assert_eq!(s.next(fx(1_000, 2), -131), fx(99, 2));
        agrees_with_single_steps(&s, -20..=1_120, 60);
    }

    /// `Num`'s size and alignment did not change with the wide decimal: an
    /// `i128` field would raise the alignment to 16 (and every `Cell` that
    /// holds a `Num` with it).
    #[test]
    fn num_size_unchanged() {
        assert_eq!((size_of::<Num>(), align_of::<Num>()), (64, 8));
        assert_eq!(size_of::<NumBuf>(), MAX_NUM_BYTES + 1);
    }

    /// The reference for a wide decimal: std's digits of `|raw|`, the point
    /// put in by hand and the integer part grouped by hand.
    fn wide_reference(raw: i128, scale: u8, grouped: bool) -> String {
        let sign = if raw < 0 { "-" } else { "" };
        format!(
            "{sign}{}",
            magnitude_reference(raw.unsigned_abs(), scale, grouped)
        )
    }

    /// [`wide_reference`] of a magnitude, with no sign.
    fn magnitude_reference(magnitude: u128, scale: u8, grouped: bool) -> String {
        let digits = magnitude.to_string();
        let scale = usize::from(scale);
        let digits = format!("{digits:0>width$}", width = scale + 1);
        let (int, frac) = digits.split_at(digits.len() - scale);
        let mut int_out = String::new();
        for (i, c) in int.chars().enumerate() {
            if grouped && i > 0 && (int.len() - i).is_multiple_of(3) {
                int_out.push(',');
            }
            int_out.push(c);
        }
        if frac.is_empty() {
            int_out
        } else {
            format!("{int_out}.{frac}")
        }
    }

    /// Past the `i64` range: the `i128` bounds grouped and not, at scale 0
    /// and at the largest scale, negatives, and a value just past `i64`.
    /// A grouped figure longer than `MAX_NUM_BYTES` is the placeholder,
    /// never a panic or a cut figure.
    #[test]
    fn wide_formats_past_i64() {
        let past = i128::from(i64::MAX) + 1;
        let cases: &[(Num, &str)] = &[
            (Num::wide(past, 0), "9223372036854775808"),
            (Num::wide(past, 0).grouped(), "9,223,372,036,854,775,808"),
            (Num::wide(-past - 1, 2), "-92233720368547758.09"),
            (
                Num::wide(-past - 1, 2).grouped(),
                "-92,233,720,368,547,758.09",
            ),
            (Num::wide(past, 2).with_sign(), "+92233720368547758.08"),
            (
                Num::wide(i128::MAX, 0),
                "170141183460469231731687303715884105727",
            ),
            (
                Num::wide(i128::MIN, 0),
                "-170141183460469231731687303715884105728",
            ),
            (
                Num::wide(i128::MAX, MAX_SCALE),
                "170141183460469231731.687303715884105727",
            ),
            (
                Num::wide(i128::MIN, MAX_SCALE),
                "-170141183460469231731.687303715884105728",
            ),
            (
                Num::wide(i128::MAX, MAX_SCALE).grouped(),
                "170,141,183,460,469,231,731.687303715884105727",
            ),
            (
                Num::wide(i128::MIN, MAX_SCALE).grouped(),
                "-170,141,183,460,469,231,731.687303715884105728",
            ),
            (
                Num::wide(i128::MIN, MAX_SCALE).grouped().with_percent(),
                "-170,141,183,460,469,231,731.687303715884105728%",
            ),
            // 39 digits, 12 separators and a sign: 52 bytes, past the 48
            // a `NumBuf` holds.
            (Num::wide(i128::MAX, 0).grouped(), "--"),
            (Num::wide(i128::MIN, 0).grouped(), "--"),
            (Num::wide(i128::MIN, 1).grouped().with_percent(), "--"),
            // Every value under 10^34 fits grouped, with a sign, a point
            // and a percent.
            (
                Num::wide(-(10_i128.pow(34) - 1), 1)
                    .grouped()
                    .with_percent(),
                "-999,999,999,999,999,999,999,999,999,999,999.9%",
            ),
            (Num::wide(-1, 2), "-0.01"),
            (Num::wide(-1, MAX_SCALE), "-0.000000000000000001"),
            (Num::wide(0, 2).with_sign(), "0.00"),
            (Num::wide(-123_456_789, 2).grouped(), "-1,234,567.89"),
            (Num::wide(1, MAX_SCALE + 1), "--"),
            (Num::wide(i128::MAX, u8::MAX), "--"),
        ];
        for &(num, want) in cases {
            assert_eq!(num.format().as_str(), want, "{num:?}");
        }
        // Every byte is in the numeric alphabet.
        for &(num, _) in cases {
            for &b in num.format().as_bytes() {
                assert!(kui_text::ALPHABET.contains(&b), "{num:?}");
            }
        }
    }

    /// A value an `i64` holds formats as `Num::scaled` does, byte for byte,
    /// at every scale and with every option; values past it match the
    /// reference over a seeded sweep of the whole `i128` range.
    #[test]
    fn wide_matches_scaled_and_the_reference() {
        let mut values = vec![0, 1, -1, i64::MAX, i64::MIN, i64::MIN + 1, 999, -1_000];
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..500 {
            let v = next();
            values.push((v >> (v % 64)).cast_signed());
        }
        for &raw in &values {
            for scale in (0..=MAX_SCALE + 1).chain([u8::MAX]) {
                let wide = Num::wide(i128::from(raw), scale);
                let scaled = Num::scaled(fx(raw, scale));
                for (a, b) in [
                    (wide, scaled),
                    (wide.grouped(), scaled.grouped()),
                    (
                        wide.with_sign().with_percent(),
                        scaled.with_sign().with_percent(),
                    ),
                ] {
                    assert_eq!(a.format(), b.format(), "{raw} at {scale}");
                }
            }
        }
        let mut wide_values = vec![i128::MAX, i128::MIN, i128::MIN + 1, 10_i128.pow(33)];
        for _ in 0..2_000 {
            let bits = (u128::from(next()) << 64) | u128::from(next());
            let v = (bits >> (next() % 128)).cast_signed();
            wide_values.push(if next() & 1 == 0 { v } else { v.wrapping_neg() });
        }
        for &raw in &wide_values {
            for scale in [0, 1, 2, 3, 9, MAX_SCALE] {
                for grouped in [false, true] {
                    let num = Num::wide(raw, scale);
                    let num = if grouped { num.grouped() } else { num };
                    let want = wide_reference(raw, scale, grouped);
                    let want = if want.len() > MAX_NUM_BYTES {
                        "--".to_owned()
                    } else {
                        want
                    };
                    assert_eq!(num.format().as_str(), want, "{raw} at {scale}");
                }
            }
        }
    }

    /// The `u128` path writes the placeholder for a figure its `NumBuf`
    /// cannot hold, whatever the options, and never panics.
    #[test]
    fn the_u128_path_writes_the_placeholder_past_its_room() {
        for decimals in 0..=MAX_SCALE {
            for sign in [Sign::None, Sign::Minus, Sign::Plus] {
                for grouped in [false, true] {
                    for percent in [false, true] {
                        let out = format_scaled_u128(u128::MAX, decimals, sign, grouped, percent);
                        let mark = match sign {
                            Sign::None => "",
                            Sign::Minus => "-",
                            Sign::Plus => "+",
                        };
                        let figure = magnitude_reference(u128::MAX, decimals, grouped);
                        let pct = if percent { "%" } else { "" };
                        let whole = format!("{mark}{figure}{pct}");
                        let want = if whole.len() > MAX_NUM_BYTES {
                            "--"
                        } else {
                            whole.as_str()
                        };
                        assert_eq!(out.as_str(), want, "{decimals} {grouped} {percent}");
                        assert!(out.len() <= MAX_NUM_BYTES);
                    }
                }
            }
        }
        assert_eq!(
            format_scaled_u128(u128::MAX, 0, Sign::Minus, true, true).as_str(),
            "--"
        );
        assert_eq!(
            format_scaled_u128(u128::MAX, 0, Sign::None, false, false).as_str(),
            "340282366920938463463374607431768211455"
        );
    }

    /// A result carries the schedule's fewest decimals, as `Steps`' doc
    /// says: 3 on a 0.10 grid is 3.0, and on a 0.05 grid 3.00.
    #[test]
    fn a_result_carries_the_schedules_fewest_decimals() {
        let dime = Steps::uniform(fx(10, 2));
        assert_eq!(dime.snap(fx(3, 0), Snap::Down), fx(30, 1));
        assert_eq!(dime.next(fx(3, 0), 1), fx(31, 1));
        assert_eq!(dime.snap(fx(3, 0), Snap::Down).rescale(2), Some(fx(300, 2)));
        assert_eq!(
            dime.next(fx(300, 2), 1),
            fx(310, 2),
            "the value's own scale when larger"
        );
        assert_eq!(
            Steps::uniform(fx(5, 2)).snap(fx(3, 0), Snap::Down),
            fx(300, 2)
        );
    }
}
