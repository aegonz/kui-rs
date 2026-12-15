//! The pattern compiler: a date or time pattern in the OS's syntax
//! (Unicode's LDML: `EEEE, MMMM d, y`, `h:mm a`) into at most
//! [`OPS_MAX`] ops, once, when a locale is derived.
//!
//! Supported letters: `G y M L d E c a h H K k m s S` and quoted literals.
//! The rest take the design's fallbacks (§3.3): a flexible day period (`B`,
//! `b`) becomes `a` with the OS's AM and PM, or the 24-hour clock when the
//! locale has none; any other field (a week, a quarter, a zone) is dropped
//! with the literal that joins it to the pattern; and a 12-hour hour is
//! never kept without its day period.

use crate::facts::{Fallbacks, Span};

/// The most ops a compiled pattern holds.
pub(crate) const OPS_MAX: usize = 24;

/// A name's width.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Width {
    /// Abbreviated (`Jan`, `Thu`).
    Short,
    /// In full (`January`, `Thursday`).
    Wide,
    /// One letter or so (`J`, `T`).
    Narrow,
}

/// How hours are numbered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cycle {
    /// `h`: 12, 1, ..., 11.
    H12,
    /// `H`: 0 to 23.
    H23,
    /// `K`: 0 to 11.
    H11,
    /// `k`: 24, 1, ..., 23.
    H24,
}

impl Cycle {
    /// Whether a day period must name the half of the day.
    pub(crate) const fn is_12_hour(self) -> bool {
        matches!(self, Self::H12 | Self::H11)
    }
}

/// One step of a compiled pattern. 4 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Op {
    /// The era (`AD`), short or wide.
    Era(Width),
    /// The year of the era: 2 writes its last two digits, any other
    /// count is the fewest digits written.
    Year(u8),
    /// The month as a number, padded to the given digits.
    Month(u8),
    /// The month's name: its width, and whether it is the standalone form
    /// (`LLLL`, a month on its own) rather than the format form (`MMMM`,
    /// in a date).
    MonthName(Width, bool),
    /// The day of the month, padded to the given digits.
    Day(u8),
    /// The weekday's name: its width, and whether standalone (`cccc`).
    Weekday(Width, bool),
    /// The hour in its cycle, padded to the given digits.
    Hour(Cycle, u8),
    /// The minute, padded.
    Minute(u8),
    /// The second, padded.
    Second(u8),
    /// The fraction of the second, to the given digits.
    Fraction(u8),
    /// AM or PM.
    DayPeriod,
    /// Text as written: its start and length in the locale's text.
    Literal(u16, u8),
}

/// A compiled pattern.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Compiled {
    ops: [Op; OPS_MAX],
    len: u8,
}

impl Compiled {
    /// The ops, in order.
    pub(crate) fn ops(&self) -> &[Op] {
        &self.ops[..usize::from(self.len)]
    }
}

/// The hours' cycle of `ops`, if they show the hour.
pub(crate) fn cycle(ops: &[Op]) -> Option<Cycle> {
    ops.iter().find_map(|op| match *op {
        Op::Hour(cycle, _) => Some(cycle),
        _ => None,
    })
}

/// Why a pattern did not compile: its form takes the next pattern of its
/// fallback chain.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Refused {
    /// No field at all.
    Empty,
    /// More than [`OPS_MAX`] ops, or a literal the ops cannot place.
    TooLong,
    /// A name the locale does not have.
    Name,
}

/// A piece before the literals are placed in the text.
enum Piece {
    Field(Op),
    Text(String),
    /// A field to drop, with the literal that joins it.
    Drop,
}

/// The names a pattern may use: whether the locale has each list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Names {
    /// The month lists, in `Dates`' order.
    pub(crate) months: [bool; 5],
    /// The weekday lists, in `Dates`' order.
    pub(crate) weekdays: [bool; 6],
    /// AM and PM.
    pub(crate) periods: bool,
    /// The short and the long eras.
    pub(crate) eras: [bool; 2],
}

/// The month list an op reads: format wide, format short, standalone
/// wide, standalone short, standalone narrow (a format narrow is the
/// standalone one, which the OS does not give apart).
pub(crate) const fn month_list(width: Width, standalone: bool) -> usize {
    match (width, standalone) {
        (Width::Wide, false) => 0,
        (Width::Short, false) => 1,
        (Width::Wide, true) => 2,
        (Width::Short, true) => 3,
        (Width::Narrow, _) => 4,
    }
}

/// The weekday list an op reads: format wide, short, narrow, then the
/// standalone ones.
pub(crate) const fn weekday_list(width: Width, standalone: bool) -> usize {
    let width = match width {
        Width::Wide => 0,
        Width::Short => 1,
        Width::Narrow => 2,
    };
    if standalone { 3 + width } else { width }
}

/// Compiles `pattern`, placing its literals with `push`, and the
/// fallbacks it took.
pub(crate) fn compile(
    pattern: &str,
    names: Names,
    push: &mut impl FnMut(&str) -> Span,
) -> Result<(Compiled, Fallbacks), Refused> {
    let mut taken = Fallbacks::NONE;
    let mut pieces = pieces(pattern, names, &mut taken);

    // Never a 12-hour clock without its period: the 24-hour one instead.
    let twelve = pieces
        .iter()
        .any(|p| matches!(p, Piece::Field(Op::Hour(c, _)) if c.is_12_hour()));
    let period = pieces
        .iter()
        .any(|p| matches!(p, Piece::Field(Op::DayPeriod)));
    if twelve && !period {
        taken |= Fallbacks::DAY_PERIOD;
    }
    if !period || !names.periods {
        for piece in &mut pieces {
            match piece {
                Piece::Field(Op::Hour(cycle, _)) if cycle.is_12_hour() => *cycle = Cycle::H23,
                Piece::Field(Op::DayPeriod) => {
                    taken |= Fallbacks::DAY_PERIOD;
                    *piece = Piece::Drop;
                }
                _ => {}
            }
        }
    }

    let pieces = drop_fields(pieces);
    let mut ops = [Op::DayPeriod; OPS_MAX];
    let mut len = 0;
    for piece in pieces {
        let op = match piece {
            Piece::Field(op) => {
                check_name(op, names)?;
                op
            }
            Piece::Text(text) => {
                let span = push(&text);
                if usize::from(span.len) != text.len() {
                    return Err(Refused::TooLong);
                }
                let len = u8::try_from(span.len).map_err(|_| Refused::TooLong)?;
                Op::Literal(span.start, len)
            }
            Piece::Drop => continue,
        };
        *ops.get_mut(len).ok_or(Refused::TooLong)? = op;
        len += 1;
    }
    let compiled = Compiled {
        ops,
        len: len as u8,
    };
    if !compiled
        .ops()
        .iter()
        .any(|op| !matches!(op, Op::Literal(..)))
    {
        return Err(Refused::Empty);
    }
    Ok((compiled, taken))
}

/// Whether the locale has the name an op reads.
fn check_name(op: Op, names: Names) -> Result<(), Refused> {
    let has = match op {
        Op::Era(Width::Wide) => names.eras[1],
        Op::Era(_) => names.eras[0],
        Op::MonthName(width, standalone) => names.months[month_list(width, standalone)],
        Op::Weekday(width, standalone) => names.weekdays[weekday_list(width, standalone)],
        Op::DayPeriod => names.periods,
        _ => true,
    };
    if has { Ok(()) } else { Err(Refused::Name) }
}

/// The pattern's fields and literals, in order: runs of one letter are
/// fields, quoted text (`''` is a quote) and every other character
/// literals.
fn pieces(pattern: &str, names: Names, taken: &mut Fallbacks) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = pattern.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                text.push('\'');
            } else {
                quoted = !quoted;
            }
            continue;
        }
        if quoted || !c.is_ascii_alphabetic() {
            text.push(c);
            continue;
        }
        let mut count = 1_u8;
        while chars.next_if_eq(&c).is_some() {
            count = count.saturating_add(1);
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(std::mem::take(&mut text)));
        }
        pieces.push(field(c, count, names, taken));
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    pieces
}

/// The field of `count` letters `c`.
fn field(c: char, count: u8, names: Names, taken: &mut Fallbacks) -> Piece {
    let name = |count: u8| match count {
        4 => Width::Wide,
        5 => Width::Narrow,
        _ => Width::Short,
    };
    let op = match c {
        'G' => Op::Era(if count == 4 {
            Width::Wide
        } else {
            Width::Short
        }),
        'y' => Op::Year(count),
        'M' | 'L' if count <= 2 => Op::Month(count),
        'M' => Op::MonthName(name(count), false),
        'L' => Op::MonthName(name(count), true),
        'd' if count <= 2 => Op::Day(count),
        'E' => Op::Weekday(name(count), false),
        'c' if count >= 3 => Op::Weekday(name(count), true),
        'a' => Op::DayPeriod,
        'h' if count <= 2 => Op::Hour(Cycle::H12, count),
        'H' if count <= 2 => Op::Hour(Cycle::H23, count),
        'K' if count <= 2 => Op::Hour(Cycle::H11, count),
        'k' if count <= 2 => Op::Hour(Cycle::H24, count),
        'm' if count <= 2 => Op::Minute(count),
        's' if count <= 2 => Op::Second(count),
        'S' => Op::Fraction(count.min(9)),
        // A flexible day period (`in the afternoon`): AM or PM when the
        // locale has them; else dropped, and the hours go to 24.
        'B' | 'b' => {
            *taken |= Fallbacks::DAY_PERIOD;
            if names.periods {
                Op::DayPeriod
            } else {
                return Piece::Drop;
            }
        }
        _ => {
            *taken |= Fallbacks::FIELD;
            return Piece::Drop;
        }
    };
    Piece::Field(op)
}

/// The pieces without the dropped fields, each with the literal that
/// joins it: the one before it, or the one after it when nothing is kept
/// before it, so a pattern never starts with a separator.
fn drop_fields(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut kept: Vec<Piece> = Vec::with_capacity(pieces.len());
    let mut skip_text = false;
    for piece in pieces {
        match piece {
            Piece::Drop => {
                if matches!(kept.last(), Some(Piece::Text(_))) {
                    kept.pop();
                }
                skip_text |= kept.is_empty();
            }
            Piece::Text(text) => {
                if !std::mem::take(&mut skip_text) {
                    kept.push(Piece::Text(text));
                }
            }
            field @ Piece::Field(_) => {
                skip_text = false;
                kept.push(field);
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Names = Names {
        months: [true; 5],
        weekdays: [true; 6],
        periods: true,
        eras: [true; 2],
    };

    /// Compiles into a fresh text and returns the ops with their literals
    /// written out.
    fn compiled(pattern: &str, names: Names) -> Result<(Vec<String>, Fallbacks), Refused> {
        let mut text = String::new();
        let mut push = |s: &str| {
            let span = Span::new(text.len(), s.len());
            text.push_str(s);
            span
        };
        let (compiled, taken) = compile(pattern, names, &mut push)?;
        let ops = compiled
            .ops()
            .iter()
            .map(|op| match *op {
                Op::Literal(start, len) => {
                    let start = usize::from(start);
                    format!("{:?}", &text[start..start + usize::from(len)])
                }
                op => format!("{op:?}"),
            })
            .collect();
        Ok((ops, taken))
    }

    #[test]
    fn fields_and_literals() {
        let (ops, taken) = compiled("EEEE, MMMM d, y 'at' h:mm\u{202f}a", ALL).unwrap();
        assert_eq!(
            ops,
            [
                "Weekday(Wide, false)",
                "\", \"",
                "MonthName(Wide, false)",
                "\" \"",
                "Day(1)",
                "\", \"",
                "Year(1)",
                "\" at \"",
                "Hour(H12, 1)",
                "\":\"",
                "Minute(2)",
                "\"\\u{202f}\"",
                "DayPeriod",
            ]
        );
        assert!(taken.is_empty());
        // A quote doubled, inside and outside quotes; standalone and
        // narrow names; every hour cycle; the fraction.
        let (ops, _) = compiled("d 'o''clock' ''LLLLL cccc HH kk KK:ss.SSS a", ALL).unwrap();
        assert_eq!(
            ops,
            [
                "Day(1)",
                "\" o'clock '\"",
                "MonthName(Narrow, true)",
                "\" \"",
                "Weekday(Wide, true)",
                "\" \"",
                "Hour(H23, 2)",
                "\" \"",
                "Hour(H24, 2)",
                "\" \"",
                "Hour(H11, 2)",
                "\":\"",
                "Second(2)",
                "\".\"",
                "Fraction(3)",
                "\" \"",
                "DayPeriod",
            ]
        );
    }

    #[test]
    fn fallbacks() {
        // A flexible day period becomes AM/PM.
        let (ops, taken) = compiled("h:mm B", ALL).unwrap();
        assert_eq!(
            ops,
            ["Hour(H12, 1)", "\":\"", "Minute(2)", "\" \"", "DayPeriod"]
        );
        assert_eq!(taken, Fallbacks::DAY_PERIOD);
        // With no AM and PM, the 24-hour clock, and the period's literal
        // dropped with it.
        let none = Names {
            periods: false,
            ..ALL
        };
        for pattern in ["h:mm B", "h:mm a", "a h:mm"] {
            let (ops, taken) = compiled(pattern, none).unwrap();
            assert_eq!(ops, ["Hour(H23, 1)", "\":\"", "Minute(2)"], "{pattern}");
            assert_eq!(taken, Fallbacks::DAY_PERIOD, "{pattern}");
        }
        // A 12-hour hour with no period at all.
        let (ops, taken) = compiled("K:mm", ALL).unwrap();
        assert_eq!(ops, ["Hour(H23, 1)", "\":\"", "Minute(2)"]);
        assert_eq!(taken, Fallbacks::DAY_PERIOD);
        // A week field and a zone dropped with the literal that joins them.
        let (ops, taken) = compiled("EEEE d MMMM y 'week' w", ALL).unwrap();
        assert_eq!(ops.len(), 7);
        assert_eq!(ops[6], "Year(1)");
        assert_eq!(taken, Fallbacks::FIELD);
        let (ops, _) = compiled("w', 'd.M.y", ALL).unwrap();
        assert_eq!(ops[0], "Day(1)");
        let (ops, _) = compiled("HH:mm zzzz", ALL).unwrap();
        assert_eq!(ops, ["Hour(H23, 2)", "\":\"", "Minute(2)"]);
        let (ops, _) = compiled("d QQQQ y", ALL).unwrap();
        assert_eq!(ops, ["Day(1)", "\" \"", "Year(1)"]);
        // A literal before a dropped first field goes with it, and so does
        // the one after: no leading separator.
        let (ops, _) = compiled("'on' w, d", ALL).unwrap();
        assert_eq!(ops, ["Day(1)"]);
        // What cannot compile.
        assert_eq!(compiled("", ALL), Err(Refused::Empty));
        assert_eq!(compiled("'only text'", ALL), Err(Refused::Empty));
        assert_eq!(compiled("w", ALL), Err(Refused::Empty));
        let long = "d.".repeat(13);
        assert_eq!(compiled(&long, ALL), Err(Refused::TooLong));
        let months = Names {
            months: [true, false, true, true, true],
            ..ALL
        };
        assert_eq!(compiled("d MMM y", months), Err(Refused::Name));
        assert!(compiled("d MMMM y", months).is_ok());
    }

    /// A literal an op cannot hold (over 255 bytes) or the locale cannot
    /// keep refuses the pattern; one with no literal compiles.
    #[test]
    fn literals_too_long_to_place() {
        let long = format!("d'{}'y", "x".repeat(256));
        assert_eq!(compiled(&long, ALL), Err(Refused::TooLong));
        let fits = format!("d'{}'y", "x".repeat(255));
        assert!(compiled(&fits, ALL).is_ok());
        let mut refuse = |_: &str| Span::default();
        assert_eq!(
            compile("d.M", ALL, &mut refuse).map(|(c, _)| c.ops().len()),
            Err(Refused::TooLong)
        );
        assert_eq!(
            compile("dM", ALL, &mut refuse).map(|(c, _)| c.ops().len()),
            Ok(2)
        );
    }

    #[test]
    fn an_op_is_four_bytes() {
        assert_eq!(size_of::<Op>(), 4);
    }
}
