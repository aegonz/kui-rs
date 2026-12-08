//! Inline fixed-capacity text buffer, exact `i128` decimal parser, validation,
//! and tick-stepping arithmetic for [`super::NumField`].
//!
//! Every operation in this module runs purely on exact integers (`i64` / `i128`
//! / `u128`) and [`Fixed`] / [`Steps`] — never `f64` — with zero heap
//! allocations.

use std::cmp::Ordering;
use std::fmt;
use std::ops::Range;

use kui_core::numeric::{Fixed, MAX_NUM_BYTES, MAX_SCALE, Num, Snap, Steps};

/// Maximum UTF-8 byte length stored inline in [`NumText`], matching
/// [`kui_core::numeric::MAX_NUM_BYTES`].
pub const NUM_TEXT_CAP: usize = MAX_NUM_BYTES;

/// Default character count used to size a [`super::NumField`] when neither
/// `.width(..)`, `.fixed_chars(..)`, nor `.clamp(..)` is configured.
pub const DEFAULT_NUM_FIELD_CHARS: u8 = 8;

/// Powers of 10 from `10^0` through `10^18` as `i128` for exact decimal scaling.
const POW10_I128: [i128; MAX_SCALE as usize + 1] = {
    let mut table = [1_i128; MAX_SCALE as usize + 1];
    let mut i = 1;
    while i <= MAX_SCALE as usize {
        table[i] = table[i - 1] * 10;
        i += 1;
    }
    table
};

/// Inline, fixed-capacity UTF-8 text buffer (`Copy`, zero heap allocations).
///
/// Holds up to [`NUM_TEXT_CAP`] bytes. All constructors and mutators maintain
/// valid UTF-8 and zero trailing slack bytes so derived equality is canonical.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NumText {
    buf: [u8; NUM_TEXT_CAP],
    len: u8,
}

impl Default for NumText {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl fmt::Debug for NumText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NumText").field(&self.as_str()).finish()
    }
}

impl fmt::Display for NumText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl NumText {
    /// Empty inline text buffer.
    pub const EMPTY: Self = Self {
        buf: [0; NUM_TEXT_CAP],
        len: 0,
    };

    /// Format an exact [`Fixed`] value into a [`NumText`] with zero heap
    /// allocations.
    #[must_use]
    pub fn from_fixed(value: Fixed) -> Self {
        let formatted = Num::scaled(value).format();
        let bytes = formatted.as_str().as_bytes();
        let mut out = Self::EMPTY;
        let len = bytes.len().min(NUM_TEXT_CAP);
        out.buf[..len].copy_from_slice(&bytes[..len]);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "len <= NUM_TEXT_CAP (48) fits u8"
        )]
        {
            out.len = len as u8;
        }
        out
    }

    /// Build a [`NumText`] from `text`, returning `None` if `text.len() > NUM_TEXT_CAP`.
    #[must_use]
    pub fn from_str_checked(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() > NUM_TEXT_CAP {
            return None;
        }
        let mut out = Self::EMPTY;
        out.buf[..bytes.len()].copy_from_slice(bytes);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "bytes.len() <= NUM_TEXT_CAP (48) fits u8"
        )]
        {
            out.len = bytes.len() as u8;
        }
        Some(out)
    }

    /// Build a sizing template of `count` `'0'` digits (`1..=NUM_TEXT_CAP`).
    #[must_use]
    pub(crate) fn zeros(count: u8) -> Self {
        let len = usize::from(count).clamp(1, NUM_TEXT_CAP);
        let mut out = Self::EMPTY;
        out.buf[..len].fill(b'0');
        #[expect(
            clippy::cast_possible_truncation,
            reason = "len <= NUM_TEXT_CAP (48) fits u8"
        )]
        {
            out.len = len as u8;
        }
        out
    }

    /// Contents as a UTF-8 string slice.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        // Every constructor and mutator copies only valid UTF-8 slices at char boundaries.
        std::str::from_utf8(&self.buf[..self.len()]).unwrap_or("")
    }

    /// Contents as raw UTF-8 bytes.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len()]
    }

    /// Byte length (`0..=NUM_TEXT_CAP`).
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Byte length as `u8`.
    #[inline]
    #[must_use]
    pub const fn len_u8(&self) -> u8 {
        self.len
    }

    /// Whether the buffer is empty.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Previous UTF-8 character boundary strictly before `byte`, or `0`.
    #[must_use]
    pub fn prev_boundary(&self, byte: usize) -> usize {
        let s = self.as_str();
        let mut idx = byte.min(s.len());
        if idx == 0 {
            return 0;
        }
        idx -= 1;
        while idx > 0 && !s.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    /// Next UTF-8 character boundary strictly after `byte`, or `self.len()`.
    #[must_use]
    pub fn next_boundary(&self, byte: usize) -> usize {
        let s = self.as_str();
        let mut idx = byte.min(s.len());
        if idx >= s.len() {
            return s.len();
        }
        idx += 1;
        while idx < s.len() && !s.is_char_boundary(idx) {
            idx += 1;
        }
        idx
    }

    /// Floor `byte` down onto a valid UTF-8 character boundary in `0..=self.len()`.
    #[must_use]
    pub fn floor_boundary(&self, byte: usize) -> usize {
        let s = self.as_str();
        let mut idx = byte.min(s.len());
        while idx > 0 && !s.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    /// Replace byte `range` with `insert` (folding `\r`/`\n` into spaces),
    /// returning the new caret offset (`range.start + insert.len()`) if it fits
    /// within [`NUM_TEXT_CAP`], or `None` if it would exceed capacity (leaving
    /// `self` unchanged).
    pub fn replace_range(&mut self, range: Range<usize>, insert: &str) -> Option<u8> {
        let old_len = self.len();
        let start = self.floor_boundary(range.start);
        let end = self.floor_boundary(range.end).max(start);

        // Normalize CR/LF into single spaces into a stack buffer first so
        // capacity check is exact before mutating `self`.
        let mut folded = [0_u8; NUM_TEXT_CAP];
        let mut insert_len = 0usize;
        let max_insert = NUM_TEXT_CAP - (old_len - (end - start));
        let bytes = insert.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\r' {
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                if insert_len >= max_insert {
                    return None;
                }
                folded[insert_len] = b' ';
                insert_len += 1;
            } else if b == b'\n' {
                if insert_len >= max_insert {
                    return None;
                }
                folded[insert_len] = b' ';
                insert_len += 1;
            } else {
                if insert_len >= max_insert {
                    return None;
                }
                folded[insert_len] = b;
                insert_len += 1;
            }
            i += 1;
        }

        let tail_len = old_len - end;
        let new_len = start + insert_len + tail_len;
        if new_len > NUM_TEXT_CAP {
            return None;
        }
        self.buf.copy_within(end..old_len, start + insert_len);
        self.buf[start..start + insert_len].copy_from_slice(&folded[..insert_len]);
        if new_len < old_len {
            self.buf[new_len..old_len].fill(0);
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "new_len and start + insert_len <= NUM_TEXT_CAP (48) fit u8"
        )]
        {
            self.len = new_len as u8;
            Some((start + insert_len) as u8)
        }
    }
}

/// Byte selection inside [`NumText`]: `anchor` is where selection started and
/// `head` is the caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct NumSelection {
    /// Byte offset where the selection started (`0..=NUM_TEXT_CAP`).
    pub anchor: u8,
    /// Byte offset of the active caret (`0..=NUM_TEXT_CAP`).
    pub head: u8,
}

impl NumSelection {
    /// Collapsed caret at `pos`.
    #[inline]
    #[must_use]
    pub const fn caret(pos: u8) -> Self {
        Self {
            anchor: pos,
            head: pos,
        }
    }

    /// Selection covering `0..len` (head at `len`).
    #[inline]
    #[must_use]
    pub const fn all(len: u8) -> Self {
        Self {
            anchor: 0,
            head: len,
        }
    }

    /// Whether the selection is a collapsed caret.
    #[inline]
    #[must_use]
    pub const fn is_caret(self) -> bool {
        self.anchor == self.head
    }

    /// Ordered byte range `start..end`.
    #[inline]
    #[must_use]
    pub const fn range(self) -> Range<usize> {
        let a = self.anchor as usize;
        let b = self.head as usize;
        if a <= b { a..b } else { b..a }
    }

    /// Clamp both endpoints onto valid character boundaries of `text`.
    #[must_use]
    pub fn clamp_to(self, text: &NumText) -> Self {
        let anchor = text.floor_boundary(self.anchor as usize);
        let head = text.floor_boundary(self.head as usize);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "offsets <= NUM_TEXT_CAP (48) fit u8"
        )]
        Self {
            anchor: anchor as u8,
            head: head as u8,
        }
    }
}

/// Why the current text in a [`super::NumField`] cannot be committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumError {
    /// Text is empty, malformed (for example `"1.2.3"` or `"abc"`), has more
    /// than [`MAX_SCALE`] decimals, or overflows `i64`.
    Parse,
    /// Parsed value is strictly below the configured clamp minimum.
    BelowMin,
    /// Parsed value is strictly above the configured clamp maximum.
    AboveMax,
    /// Parsed value does not lie on the configured [`Steps`] tick grid.
    OffStep,
}

impl fmt::Display for NumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Parse => "invalid number",
            Self::BelowMin => "below minimum",
            Self::AboveMax => "above maximum",
            Self::OffStep => "off tick step",
        })
    }
}

/// Compare two exact [`Fixed`] decimals numerically in `i128`.
///
/// Returns `None` if either value has `scale > MAX_SCALE`.
#[must_use]
pub(crate) const fn cmp_fixed(a: Fixed, b: Fixed) -> Option<Ordering> {
    if a.scale > MAX_SCALE || b.scale > MAX_SCALE {
        return None;
    }
    let scale = if a.scale >= b.scale { a.scale } else { b.scale };
    let ax = (a.raw as i128) * POW10_I128[(scale - a.scale) as usize];
    let bx = (b.raw as i128) * POW10_I128[(scale - b.scale) as usize];
    if ax < bx {
        Some(Ordering::Less)
    } else if ax > bx {
        Some(Ordering::Greater)
    } else {
        Some(Ordering::Equal)
    }
}

/// Whether `text` from a key press consists solely of characters accepted for
/// numeric entry (`0-9`, `.`, `-`, `+`, `,`). Letters and other characters
/// return `false` so [`super::NumField`] returns `Handled::No`.
#[must_use]
pub(crate) fn is_numeric_key_text(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b','))
}

/// Parse an exact decimal string into [`Fixed`] using integer arithmetic only
/// (never `f64`).
///
/// Rules:
/// - Leading and trailing whitespace (any Unicode space) is trimmed.
/// - Optional leading `'+'` or `'-'`.
/// - Grouping commas are accepted in the integer part when properly grouped
///   (for example `"1,234.50"`, `"12,345,678"`); misplaced or repeated commas
///   (`",100"`, `"1,,000"`, `"1,23"`, `"1.2,3"`) are rejected.
/// - Leading decimal forms like `".05"` and `"-.5"` are accepted; bare `"."`
///   and trailing decimal `"3."` are rejected.
/// - Multiple decimal points (`"1.2.3"`), letters (`"abc"`, `"1e5"`), scales
///   past [`MAX_SCALE`], and values overflowing `i64` are rejected.
#[must_use]
pub(crate) fn parse_fixed(input: &str) -> Option<Fixed> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let (neg, rest) = match bytes[0] {
        b'-' => (true, &trimmed[1..]),
        b'+' => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if rest.is_empty() {
        return None;
    }

    let (int_part, frac_part) = match rest.split_once('.') {
        Some((before, after)) => {
            if after.is_empty() || after.contains('.') {
                return None;
            }
            (before, Some(after))
        }
        None => (rest, None),
    };

    if int_part.is_empty() && frac_part.is_none() {
        return None;
    }

    // Validate integer part (with optional standard thousands commas).
    if !int_part.is_empty() {
        if int_part.contains(',') {
            let mut groups = int_part.split(',');
            let first = groups.next()?;
            if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            for group in groups {
                if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
            }
        } else if !int_part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }

    // Validate fractional part (no commas, digits only, <= MAX_SCALE).
    let scale = match frac_part {
        Some(frac) => {
            if frac.len() > usize::from(MAX_SCALE) || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "frac.len() <= MAX_SCALE (18) fits u8"
            )]
            {
                frac.len() as u8
            }
        }
        None => 0,
    };

    // Accumulate exact unsigned magnitude in u128, then range-check into i64.
    let mut mag: u128 = 0;
    for &b in int_part.as_bytes() {
        if b == b',' {
            continue;
        }
        let digit = u128::from(b - b'0');
        mag = mag.checked_mul(10)?.checked_add(digit)?;
    }
    if let Some(frac) = frac_part {
        for &b in frac.as_bytes() {
            let digit = u128::from(b - b'0');
            mag = mag.checked_mul(10)?.checked_add(digit)?;
        }
    }

    let max_pos = i64::MAX as u128;
    let raw = if neg {
        if mag == 0 {
            0
        } else if mag == max_pos + 1 {
            i64::MIN
        } else if mag <= max_pos {
            #[expect(clippy::cast_possible_truncation, reason = "mag <= i64::MAX")]
            {
                -(mag as i64)
            }
        } else {
            return None;
        }
    } else if mag <= max_pos {
        #[expect(clippy::cast_possible_truncation, reason = "mag <= i64::MAX")]
        {
            mag as i64
        }
    } else {
        return None;
    };

    Some(Fixed::new(raw, scale))
}

/// Validate `text` against an optional [`Steps`] schedule and optional
/// `(min, max)` clamp, returning the exact [`Fixed`] value on success or the
/// specific [`NumError`] reason on failure.
pub(crate) fn validate_draft(
    text: &str,
    steps: Option<Steps>,
    clamp: Option<(Fixed, Fixed)>,
) -> Result<Fixed, NumError> {
    let parsed = parse_fixed(text).ok_or(NumError::Parse)?;
    if let Some((min, max)) = clamp {
        if cmp_fixed(parsed, min) == Some(Ordering::Less) {
            return Err(NumError::BelowMin);
        }
        if cmp_fixed(parsed, max) == Some(Ordering::Greater) {
            return Err(NumError::AboveMax);
        }
    }
    if let Some(schedule) = steps {
        if !schedule.on_step(parsed) {
            return Err(NumError::OffStep);
        }
        // Preserve exact numerical value while adopting at least the schedule's
        // canonical scale (for example, "3" on a 0.05 grid becomes 3.00).
        Ok(schedule.snap(parsed, Snap::Nearest))
    } else {
        Ok(parsed)
    }
}

/// Step `base` by `delta` ticks (`+1`, `-1`, `+5`, `-5`, ...) using `steps`
/// (or 1 unit of `base`'s own scale when `steps` is `None`) and clamp to
/// `clamp`, purely in exact integers (never `f64`).
///
/// A clamped result takes the decimals of the step it replaces when that is
/// exact (a wall written `100.0` reached from `99` by whole steps is `100`),
/// and a step from a value inside the range never moves against its own
/// direction: up from an off-grid maximum stays there instead of snapping
/// down onto the grid. A value outside the range is clamped into it in
/// either direction.
#[must_use]
pub(crate) fn step_value(
    base: Fixed,
    delta: i32,
    steps: Option<Steps>,
    clamp: Option<(Fixed, Fixed)>,
) -> Fixed {
    let next = if let Some(schedule) = steps {
        schedule.next(base, delta)
    } else if base.scale <= MAX_SCALE {
        Steps::uniform(Fixed::new(1, base.scale)).next(base, delta)
    } else {
        base
    };
    let Some((min, max)) = clamp else {
        return next;
    };
    let clamped = if cmp_fixed(next, min) == Some(Ordering::Less) {
        match steps {
            Some(schedule) if !schedule.on_step(min) => {
                let up = schedule.snap(min, Snap::Up);
                if cmp_fixed(up, max) != Some(Ordering::Greater) {
                    up
                } else {
                    min
                }
            }
            Some(schedule) => schedule.snap(min, Snap::Nearest),
            None => min,
        }
    } else if cmp_fixed(next, max) == Some(Ordering::Greater) {
        match steps {
            Some(schedule) if !schedule.on_step(max) => {
                let down = schedule.snap(max, Snap::Down);
                if cmp_fixed(down, min) != Some(Ordering::Less) {
                    down
                } else {
                    max
                }
            }
            Some(schedule) => schedule.snap(max, Snap::Nearest),
            None => max,
        }
    } else {
        return next;
    };
    let clamped = fit_scale(clamped, next.scale);
    let inside = cmp_fixed(base, min) != Some(Ordering::Less)
        && cmp_fixed(base, max) != Some(Ordering::Greater);
    let backwards = match delta.cmp(&0) {
        Ordering::Greater => cmp_fixed(clamped, base) == Some(Ordering::Less),
        Ordering::Less => cmp_fixed(clamped, base) == Some(Ordering::Greater),
        Ordering::Equal => false,
    };
    if inside && backwards { base } else { clamped }
}

/// `value` with `scale` decimals when that is exact and an `i64` holds it
/// (more decimals, or trailing zeros dropped), else `value` as it is.
fn fit_scale(value: Fixed, scale: u8) -> Fixed {
    if value.scale < scale {
        return value.rescale(scale).unwrap_or(value);
    }
    let mut fitted = value;
    while fitted.scale > scale && fitted.raw % 10 == 0 {
        fitted = Fixed::new(fitted.raw / 10, fitted.scale - 1);
    }
    if fitted.scale == scale { fitted } else { value }
}

/// Build a sizing template from a [`Fixed`] endpoint by replacing digits with
/// `'0'` so `Measure` measures the endpoint's exact character pattern (`9999.99`
/// -> `0000.00`, `-99.99` -> `-00.00`).
#[must_use]
pub(crate) fn fixed_sizing_template(value: Fixed) -> NumText {
    let mut text = NumText::from_fixed(value);
    let len = text.len();
    for b in &mut text.buf[..len] {
        if b.is_ascii_digit() {
            *b = b'0';
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use kui_core::numeric::Step;

    use super::*;

    fn two_tier_steps() -> Steps {
        Steps::try_new(&[
            Step {
                from: Fixed::new(0, 2),
                step: Fixed::new(5, 2),
            },
            Step {
                from: Fixed::new(300, 2),
                step: Fixed::new(10, 2),
            },
        ])
        .expect("valid two-tier schedule")
    }

    #[test]
    fn parse_fixed_accepts_exact_decimals_and_grouping_commas() {
        assert_eq!(parse_fixed("0"), Some(Fixed::new(0, 0)));
        assert_eq!(parse_fixed("37"), Some(Fixed::new(37, 0)));
        assert_eq!(parse_fixed("+37"), Some(Fixed::new(37, 0)));
        assert_eq!(parse_fixed("-2.95"), Some(Fixed::new(-295, 2)));
        assert_eq!(parse_fixed("  1,234.50 "), Some(Fixed::new(123_450, 2)));
        assert_eq!(
            parse_fixed("-12,345,678.90"),
            Some(Fixed::new(-1_234_567_890, 2))
        );
        assert_eq!(parse_fixed(".05"), Some(Fixed::new(5, 2)));
        assert_eq!(parse_fixed("-.5"), Some(Fixed::new(-5, 1)));
        assert_eq!(parse_fixed("-0.00"), Some(Fixed::new(0, 2)));
        assert_eq!(
            parse_fixed("-9223372036854775808"),
            Some(Fixed::new(i64::MIN, 0))
        );
        assert_eq!(
            parse_fixed("9223372036854775807"),
            Some(Fixed::new(i64::MAX, 0))
        );
    }

    #[test]
    fn parse_fixed_rejects_malformed_and_overflow() {
        for bad in [
            "",
            "   ",
            "-",
            "+",
            ".",
            "-.",
            "3.",
            "1.2.3",
            "abc",
            "12abc",
            "1e5",
            ",100",
            "1,,000",
            "1,23",
            "1234,567",
            "1.2,3",
            "9223372036854775808",
            "-9223372036854775809",
            "0.0000000000000000001", // 19 decimals > MAX_SCALE
        ] {
            assert_eq!(parse_fixed(bad), None, "expected None for {bad:?}");
        }
    }

    #[test]
    fn boundary_stepping_is_exact_both_ways() {
        let steps = two_tier_steps();
        assert_eq!(
            step_value(Fixed::new(295, 2), 1, Some(steps), None),
            Fixed::new(300, 2)
        );
        assert_eq!(
            step_value(Fixed::new(300, 2), -1, Some(steps), None),
            Fixed::new(295, 2)
        );
        assert_eq!(
            step_value(Fixed::new(300, 2), 1, Some(steps), None),
            Fixed::new(310, 2)
        );
        assert_eq!(
            step_value(Fixed::new(310, 2), -1, Some(steps), None),
            Fixed::new(300, 2)
        );
        // Shift x5 across the boundary both ways.
        assert_eq!(
            step_value(Fixed::new(295, 2), 5, Some(steps), None),
            Fixed::new(340, 2)
        );
        assert_eq!(
            step_value(Fixed::new(310, 2), -5, Some(steps), None),
            Fixed::new(280, 2)
        );
    }

    #[test]
    fn validate_and_clamp_enforce_bounds_and_grid() {
        let steps = two_tier_steps();
        let clamp = Some((Fixed::new(5, 2), Fixed::new(500, 2)));
        assert_eq!(
            validate_draft("2.95", Some(steps), clamp),
            Ok(Fixed::new(295, 2))
        );
        assert_eq!(
            validate_draft("3", Some(steps), clamp),
            Ok(Fixed::new(300, 2))
        );
        assert_eq!(
            validate_draft("2.97", Some(steps), clamp),
            Err(NumError::OffStep)
        );
        assert_eq!(
            validate_draft("0.00", Some(steps), clamp),
            Err(NumError::BelowMin)
        );
        assert_eq!(
            validate_draft("5.10", Some(steps), clamp),
            Err(NumError::AboveMax)
        );
        assert_eq!(
            validate_draft("1.2.3", Some(steps), clamp),
            Err(NumError::Parse)
        );
        // Stepping stops cleanly at clamp edges.
        assert_eq!(
            step_value(Fixed::new(10, 2), -5, Some(steps), clamp),
            Fixed::new(5, 2)
        );
        assert_eq!(
            step_value(Fixed::new(490, 2), 5, Some(steps), clamp),
            Fixed::new(500, 2)
        );
    }

    #[test]
    fn clamped_step_keeps_the_steps_decimals() {
        // A wall written with more decimals than the field steps in: the
        // clamped step keeps whole units, so the value and its text do not
        // change at the wall and the next step is still one unit.
        let clamp = Some((Fixed::new(0, 0), Fixed::new(1000, 1)));
        assert_eq!(
            step_value(Fixed::new(100, 0), 1, None, clamp),
            Fixed::new(100, 0)
        );
        assert_eq!(
            step_value(Fixed::new(99, 0), 5, None, clamp),
            Fixed::new(100, 0)
        );
        // Not exact at the step's decimals: the bound keeps its own, all of
        // them (100.50 stays 100.50, not 100.5).
        let clamp = Some((Fixed::new(0, 0), Fixed::new(1005, 1)));
        assert_eq!(
            step_value(Fixed::new(100, 0), 1, None, clamp),
            Fixed::new(1005, 1)
        );
        let clamp = Some((Fixed::new(0, 0), Fixed::new(10050, 2)));
        assert_eq!(
            step_value(Fixed::new(100, 0), 1, None, clamp),
            Fixed::new(10050, 2)
        );
        // A grid step reaching a wall written with fewer decimals takes the
        // grid's (5 on a 0.05 grid is 5.00).
        let clamp = Some((Fixed::new(5, 2), Fixed::new(5, 0)));
        assert_eq!(
            step_value(Fixed::new(490, 2), 5, Some(two_tier_steps()), clamp),
            Fixed::new(500, 2)
        );
    }

    #[test]
    fn step_from_inside_the_range_never_moves_backwards() {
        let grid = Steps::uniform(Fixed::new(5, 2));
        // Off-grid walls: 0.03 and 4.97 on a 0.05 grid.
        let clamp = Some((Fixed::new(3, 2), Fixed::new(497, 2)));
        // Up at the off-grid maximum stays there; it does not snap down to
        // 4.95.
        assert_eq!(
            step_value(Fixed::new(497, 2), 1, Some(grid), clamp),
            Fixed::new(497, 2)
        );
        // Down at the off-grid minimum stays there; it does not snap up to
        // 0.05.
        assert_eq!(
            step_value(Fixed::new(3, 2), -1, Some(grid), clamp),
            Fixed::new(3, 2)
        );
        // Up from below the top wall still clamps onto the grid under it.
        assert_eq!(
            step_value(Fixed::new(490, 2), 5, Some(grid), clamp),
            Fixed::new(495, 2)
        );
        // From outside the range a step clamps in, whichever way it moves.
        assert_eq!(
            step_value(Fixed::new(600, 2), 1, Some(grid), clamp),
            Fixed::new(495, 2)
        );
        assert_eq!(
            step_value(Fixed::new(-100, 2), -1, Some(grid), clamp),
            Fixed::new(5, 2)
        );
    }

    #[test]
    fn num_text_inline_edit_and_capacity_bound() {
        let mut text = NumText::from_fixed(Fixed::new(295, 2));
        assert_eq!(text.as_str(), "2.95");
        assert_eq!(text.replace_range(0..4, "37"), Some(2));
        assert_eq!(text.as_str(), "37");
        assert_eq!(text.replace_range(1..1, "."), Some(2));
        assert_eq!(text.as_str(), "3.7");
        // Over-capacity edit is refused and leaves text intact.
        let huge = "9".repeat(NUM_TEXT_CAP + 1);
        assert_eq!(text.replace_range(0..0, &huge), None);
        assert_eq!(text.as_str(), "3.7");
    }
}
