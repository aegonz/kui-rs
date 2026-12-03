//! [`TimeFmt`]: a local time of day written as ASCII into a fixed buffer.

use crate::NS_PER_S;

/// The buffer [`TimeFmt::write`] fills: the longest form, `HH:MM:SS.mmm`,
/// is 12 bytes.
pub const TIME_BYTES: usize = 16;

const NS_PER_DAY: i64 = 86_400 * NS_PER_S;
const NS_PER_MS: i64 = 1_000_000;

/// Which half of a 12-hour day a written time is in; [`Meridiem::None`] on
/// a 24-hour clock. A clock draws it beside the time, as its own label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Meridiem {
    /// Midnight to one millisecond before noon.
    Am,
    /// Noon to one millisecond before midnight.
    Pm,
    /// A 24-hour clock.
    None,
}

/// How a time of day is written.
///
/// On a 24-hour clock the hour has two digits (`09:05:03.250`); on a
/// 12-hour clock it has no leading zero and runs 12, 1, ... 11
/// (`9:05:03.250` with [`Meridiem::Am`]). Milliseconds are written only
/// with seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct TimeFmt {
    /// A 12-hour clock with its [`Meridiem`], else a 24-hour one.
    pub hour12: bool,
    /// `:SS` after the minutes.
    pub seconds: bool,
    /// `.mmm` after the seconds (with `seconds` only).
    pub millis: bool,
}

impl TimeFmt {
    /// `HH:MM:SS.mmm`: an order's or a fill's time column.
    pub const COLUMN: Self = Self {
        hour12: false,
        seconds: true,
        millis: true,
    };

    /// Write `local_ns`'s time of day (a zone's local time in Unix-epoch
    /// nanoseconds, [`crate::OffsetCache::local_ns`]) into `out` and return
    /// how many bytes it took, with the meridiem. The instant is floored
    /// (Euclidean) to the finest unit written, so a time before 1970 is
    /// written as the time of day it falls in, and 12:59:59.9999 without
    /// milliseconds is 12:59:59. Every byte is an ASCII digit, `:` or `.`;
    /// the bytes past the length are left as they were.
    pub fn write(&self, local_ns: i64, out: &mut [u8; TIME_BYTES]) -> (usize, Meridiem) {
        // Nanoseconds into the day: never negative, so each division below
        // floors.
        let day_ns = local_ns.rem_euclid(NS_PER_DAY);
        let second = day_ns / NS_PER_S;
        let (hour, minute, sec) = (second / 3600, second / 60 % 60, second % 60);
        let ms = day_ns % NS_PER_S / NS_PER_MS;
        let (hour, meridiem) = if self.hour12 {
            let meridiem = if hour < 12 {
                Meridiem::Am
            } else {
                Meridiem::Pm
            };
            (if hour % 12 == 0 { 12 } else { hour % 12 }, meridiem)
        } else {
            (hour, Meridiem::None)
        };
        let mut len = 0;
        if self.hour12 && hour < 10 {
            out[0] = digit(hour);
            len = 1;
        } else {
            two(out, &mut len, hour);
        }
        out[len] = b':';
        len += 1;
        two(out, &mut len, minute);
        if self.seconds {
            out[len] = b':';
            len += 1;
            two(out, &mut len, sec);
            if self.millis {
                out[len] = b'.';
                out[len + 1] = digit(ms / 100);
                out[len + 2] = digit(ms / 10 % 10);
                out[len + 3] = digit(ms % 10);
                len += 4;
            }
        }
        (len, meridiem)
    }
}

/// The ASCII digit of `d`, `0..=9`.
const fn digit(d: i64) -> u8 {
    b'0' + d as u8
}

/// `v` (`0..=99`) as two digits at `out[*len..]`.
fn two(out: &mut [u8; TIME_BYTES], len: &mut usize, v: i64) {
    out[*len] = digit(v / 10);
    out[*len + 1] = digit(v % 10);
    *len += 2;
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3600 * NS_PER_S;
    const M: i64 = 60 * NS_PER_S;
    const S: i64 = NS_PER_S;
    const MS: i64 = NS_PER_MS;

    fn written(f: TimeFmt, local_ns: i64) -> (String, Meridiem) {
        let mut out = [b'#'; TIME_BYTES];
        let (len, meridiem) = f.write(local_ns, &mut out);
        assert!(out[len..].iter().all(|&b| b == b'#'), "past the length");
        let text = std::str::from_utf8(&out[..len]).expect("ASCII").to_owned();
        assert!(
            text.bytes()
                .all(|b| b.is_ascii_digit() || b == b':' || b == b'.'),
            "{text}"
        );
        (text, meridiem)
    }

    /// A form by its code: `24` or `12`, then `s` for seconds and `m` for
    /// milliseconds.
    fn fmt(code: &str) -> TimeFmt {
        TimeFmt {
            hour12: code.starts_with("12"),
            seconds: code.contains('s'),
            millis: code.contains('m'),
        }
    }

    /// Every form, byte for byte, over the hours a 12-hour clock turns at.
    #[test]
    fn byte_exact_forms() {
        use Meridiem::{Am, None, Pm};
        let day = 20_000 * 24 * H;
        let t = 9 * H + 5 * M + 3 * S + 250 * MS;
        let last = 23 * H + 59 * M + 59 * S + 999 * MS;
        let rows: [(i64, &str, &str, Meridiem); 16] = [
            (t, "24sm", "09:05:03.250", None),
            (t, "24s", "09:05:03", None),
            (t, "24", "09:05", None),
            (t, "24m", "09:05", None),
            (t, "12sm", "9:05:03.250", Am),
            (t, "12s", "9:05:03", Am),
            (t, "12", "9:05", Am),
            (0, "24sm", "00:00:00.000", None),
            (0, "12sm", "12:00:00.000", Am),
            (12 * H - MS, "12sm", "11:59:59.999", Am),
            (12 * H, "12sm", "12:00:00.000", Pm),
            (13 * H + 7 * MS, "12sm", "1:00:00.007", Pm),
            (last, "24sm", "23:59:59.999", None),
            (last, "12sm", "11:59:59.999", Pm),
            (16 * H + 24 * M + 59 * S, "12s", "4:24:59", Pm),
            (16 * H + 24 * M + 59 * S, "24", "16:24", None),
        ];
        for (at, code, text, meridiem) in rows {
            let f = fmt(code);
            assert_eq!(written(f, day + at), (text.to_owned(), meridiem), "{f:?}");
        }
        assert_eq!(TimeFmt::COLUMN, fmt("24sm"));
    }

    /// Floors to the finest unit written, never rounds: a nanosecond before
    /// the next millisecond, second or minute is still the one before.
    #[test]
    fn floors_to_the_finest_unit_written() {
        let at = 10 * H + 59 * M + 59 * S + 999 * MS + 999_999;
        assert_eq!(written(fmt("24sm"), at).0, "10:59:59.999");
        assert_eq!(written(fmt("24s"), at).0, "10:59:59");
        assert_eq!(written(fmt("24"), at).0, "10:59");
    }

    /// Before 1970 the time of day is the Euclidean remainder: one
    /// nanosecond before the epoch is 23:59:59.999 of the day before, where
    /// a truncating remainder would write a negative time.
    #[test]
    fn instants_before_1970_floor_into_their_day() {
        let f = TimeFmt::COLUMN;
        assert_eq!(written(f, -1).0, "23:59:59.999");
        assert_eq!(written(f, -S).0, "23:59:59.000");
        assert_eq!(written(f, -S - 1).0, "23:59:58.999");
        assert_eq!(written(f, -24 * H).0, "00:00:00.000");
        assert_eq!(written(f, i64::MIN).0, "00:12:43.145");
        assert_eq!(written(f, i64::MAX).0, "23:47:16.854");
        assert_eq!(
            written(fmt("12sm"), -1),
            ("11:59:59.999".to_owned(), Meridiem::Pm)
        );
    }
}
