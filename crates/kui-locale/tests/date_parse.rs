//! Dates read back from text (design note §3.8, §9): the orders and forms
//! (test 24), every fixture's own date forms read back (test 25), ISO 8601
//! with times and offsets, the errors, and untrusted text: no input panics
//! or allocates, and a long one stops at its thirteenth part.

use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::testing::{FIXTURE_IDS, fixture};
use kui_locale::{
    CivilDate, CivilDateTime, DATE_TOKENS_MAX, DATE_WORD_MAX, DateError, DateForm, DateOrder,
    DateParse, Locale, ParsedDate, date, detect_order, parse_date,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

fn day(year: i32, month: u8, day: u8) -> CivilDate {
    CivilDate::new(year, month, day).unwrap()
}

fn locale(id: &str) -> Locale {
    Locale::from_raw(&fixture(id).raw).0
}

const TODAY: CivilDate = match CivilDate::new(2026, 12, 17) {
    Some(today) => today,
    None => panic!("a date"),
};

/// The most pieces one word is cut into (`日水曜日` is two).
const PIECES: u16 = 4;

fn opts() -> DateParse {
    DateParse::new(TODAY)
}

/// The date `text` reads as under `loc`, at midnight.
fn reads(text: &str, loc: &Locale) -> Result<CivilDate, DateError> {
    parse_date(text, loc, opts()).map(|parsed| {
        assert!(
            !parsed.time && parsed.offset_s.is_none(),
            "{text}: {parsed:?}"
        );
        parsed.at.date()
    })
}

/// Test 24: the locales' orders, ISO 8601, names in either form, the
/// two-digit year's window and the day-in-month check.
#[test]
fn date_parse_orders() {
    let (de, en_us, en_gb, ja, ru, es) = (
        locale("de_DE"),
        locale("en_US"),
        locale("en_GB"),
        locale("ja_JP"),
        locale("ru_RU"),
        locale("es_ES"),
    );
    let ninth = Ok(day(2026, 12, 9));
    for (text, loc) in [
        ("9.12.2026", &de),
        ("09.12.2026", &de),
        ("12/9/2026", &en_us),
        ("9/12/2026", &en_gb),
        ("2026/12/09", &ja),
        ("2026年12月9日", &ja),
        ("2026年12月9日水曜日", &ja),
        ("2026年12月9日(水)", &ja),
        ("2026年12月9日（水）", &ja),
        ("２０２６/１２/０９", &ja),
        ("2026-12-09", &de),
        ("2026-12-09", &en_us),
        ("20261209", &en_gb),
        ("2026-12-09, Mittwoch", &de),
        ("2026-12-09 Mittwoch", &de),
        ("9. Dez. 2026", &de),
        ("9. Dezember 2026", &de),
        ("9 dezember 2026", &de),
        ("Dec 9, 2026", &en_us),
        ("december 9, 2026", &en_us),
        ("Wednesday, December 9, 2026", &en_us),
        ("9 Dec 2026", &en_gb),
        ("9 декабря 2026 г.", &ru),
        ("9 декабрь 2026", &ru),
        ("9 дек. 2026 г.", &ru),
        ("9 de diciembre de 2026", &es),
        ("miércoles, 9 de diciembre de 2026", &es),
        ("  9.12.2026\u{200f} ", &de),
        ("12/9/26", &en_us),
        ("Dec 9, 26", &en_us),
        ("Dec 9 ’26", &en_us),
    ] {
        assert_eq!(reads(text, loc), ninth, "{text}");
    }
    // A first number of four digits is the year whatever the locale's
    // order.
    assert_eq!(reads("2026-1-5", &de), Ok(day(2026, 1, 5)));
    // The window: 80 years back, 19 on.
    assert_eq!(reads("1/1/46", &en_us), Ok(day(1946, 1, 1)));
    assert_eq!(reads("1/1/45", &en_us), Ok(day(2045, 1, 1)));
    assert_eq!(reads("31.12.99", &de), Ok(day(1999, 12, 31)));
    // A short weekday that is the patterns' word too is the weekday when
    // not right after a number: Monday is not the 9th.
    assert_eq!(reads("2026年12月9日(月)", &ja), Err(DateError::Weekday));
    // Spanish `mar` is March, or Tuesday when another month or three
    // numbers come; then the date must be a Tuesday.
    let es_march = Ok(day(2026, 3, 8));
    assert_eq!(reads("8 mar 2026", &es), es_march);
    assert_eq!(reads("mar, 8 dic 2026", &es), Ok(day(2026, 12, 8)));
    assert_eq!(reads("8 dic 2026, mar", &es), Ok(day(2026, 12, 8)));
    assert_eq!(reads("mié, 8 dic 2026", &es), Err(DateError::Weekday));
    assert_eq!(reads("mar 8/12/2026", &es), Ok(day(2026, 12, 8)));
    assert_eq!(reads("mar 9/12/2026", &es), Err(DateError::Weekday));
    // Pinned: with no year, `mar 8/12` is `8 mar 12`, March of 2012.
    assert_eq!(reads("mar 8/12", &es), Ok(day(2012, 3, 8)));
    // After a word's first piece, a tie is a weekday's: `日月` is the day
    // and Monday, and the 9th is a Wednesday.
    assert_eq!(reads("2026年12月9日月", &ja), Err(DateError::Weekday));
    // Typed with spaces before the units, `月` and `日` are two weekdays:
    // refused, never misread.
    assert_eq!(
        reads("2026年 12 月 9 日", &ja),
        Err(DateError::Character { at: 17 })
    );
    // A year with its era is as written; before Christ, 1 is year 0.
    assert_eq!(reads("15. März 44 v. Chr.", &de), Ok(day(-43, 3, 15)));
    assert_eq!(reads("15. März 44 n. Chr.", &de), Ok(day(44, 3, 15)));
    assert_eq!(reads("1.1.0 v. Chr.", &de), Err(DateError::YearRange));
    // Days in the month.
    assert_eq!(reads("31.2.2026", &de), Err(DateError::NoSuchDay));
    assert_eq!(reads("29.2.2026", &de), Err(DateError::NoSuchDay));
    assert_eq!(reads("29.2.2028", &de), Ok(day(2028, 2, 29)));
    assert_eq!(reads("2026-02-30", &de), Err(DateError::NoSuchDay));
    assert_eq!(reads("9.13.2026", &de), Err(DateError::NoSuchDay));
    // An order given for an import.
    let us_order = opts().order(DateOrder::MonthDayYear);
    assert_eq!(
        parse_date("12/9/2026", &en_gb, us_order).map(|p| p.at.date()),
        ninth
    );
}

/// Test 25: every fixture's numeric and named date forms read back as
/// the date written, across the two-digit window; and every fixture's
/// month names in both forms, so Russian's format (genitive) and
/// standalone names are both read.
#[test]
fn date_forms_round_trip() {
    let forms = [
        DateForm::Numeric,
        DateForm::Medium,
        DateForm::Long,
        DateForm::Full,
    ];
    let first = day(1947, 1, 1).days();
    let last = day(2045, 12, 31).days();
    // Each locale and form's failures: how many, and the first.
    let mut failures = std::collections::BTreeMap::new();
    let mut read = 0;
    for id in FIXTURE_IDS {
        let loc = locale(id);
        let mut days = first;
        while days <= last {
            let d = CivilDate::from_days(days).unwrap();
            let at = CivilDateTime::new(d, 0, 0, 0, 0).unwrap();
            for form in forms {
                let text = date(at, form, &loc);
                read += 1;
                match reads(text.as_str(), &loc) {
                    Ok(got) if got == d => {}
                    other => {
                        let first = format!("{:?}: {other:?}", text.as_str());
                        failures
                            .entry(format!("{id} {form:?}"))
                            .or_insert((0, first))
                            .0 += 1;
                    }
                }
            }
            days += 37;
        }
    }
    // Every fixture's month names, format and standalone, wide and short,
    // read in a date: Russian's `декабря` and `декабрь` are both December.
    for id in FIXTURE_IDS {
        let raw = fixture(id).raw;
        let loc = locale(id);
        // The word cap holds three of every name's words.
        let names = [
            &raw.months,
            &raw.months_short,
            &raw.months_standalone,
            &raw.months_standalone_short,
            &raw.weekdays,
            &raw.weekdays_short,
            &raw.weekdays_standalone,
            &raw.weekdays_standalone_short,
            &raw.eras,
            &raw.eras_long,
        ];
        for word in names.into_iter().flatten().flat_map(|name| name.split(' ')) {
            assert!(word.len() * 3 <= DATE_WORD_MAX, "{id} {word}");
        }
        let lists = [
            ("format", &raw.months),
            ("format short", &raw.months_short),
            ("standalone", &raw.months_standalone),
            ("standalone short", &raw.months_standalone_short),
        ];
        for (list, names) in lists {
            for (month, name) in (1..).zip(names) {
                // `12월`, `12月`: the month's number and a word, read as
                // the numeric date's.
                if name.starts_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
                let text = format!("9 {name} 2026");
                read += 1;
                match reads(&text, &loc) {
                    Ok(got) if got == day(2026, month, 9) => {}
                    other => {
                        let first = format!("{text:?}: {other:?}");
                        failures
                            .entry(format!("{id} {list}"))
                            .or_insert((0, first))
                            .0 += 1;
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "of {read} read: {failures:#?}");
}

/// ISO 8601's times and offsets, extended and basic.
#[test]
fn iso_times_and_offsets() {
    let de = locale("de_DE");
    let at = |h, m, s, ns| CivilDateTime::new(day(2026, 12, 9), h, m, s, ns).unwrap();
    for (text, want_at, offset_s) in [
        ("2026-12-09T14:30", at(14, 30, 0, 0), None),
        ("2026-12-09 14:30:05", at(14, 30, 5, 0), None),
        (
            "2026-12-09T14:30:05.25+01:00",
            at(14, 30, 5, 250_000_000),
            Some(3_600),
        ),
        (
            "2026-12-09T14:30:05,5Z",
            at(14, 30, 5, 500_000_000),
            Some(0),
        ),
        ("2026-12-09t14:30-0500", at(14, 30, 0, 0), Some(-18_000)),
        (
            "2026-12-09T14:30\u{2212}03:30",
            at(14, 30, 0, 0),
            Some(-12_600),
        ),
        ("2026-12-09T14:30+01", at(14, 30, 0, 0), Some(3_600)),
        ("20261209T143005Z", at(14, 30, 5, 0), Some(0)),
        ("20261209T1430+0100", at(14, 30, 0, 0), Some(3_600)),
        (
            "2026-12-09T00:00:00.123456789123",
            at(0, 0, 0, 123_456_789),
            None,
        ),
    ] {
        assert_eq!(
            parse_date(text, &de, opts()),
            Ok(ParsedDate {
                at: want_at,
                time: true,
                offset_s
            }),
            "{text}"
        );
    }
}

/// Each error, at the first fault.
#[test]
fn errors_name_the_first_fault() {
    let (de, en, ja) = (locale("de_DE"), locale("en_US"), locale("ja_JP"));
    let at = |at| Err(DateError::Character { at });
    for (text, loc, want) in [
        ("", &de, Err(DateError::Empty)),
        (" \u{200f}. ,", &de, Err(DateError::Empty)),
        ("9.12.", &de, Err(DateError::Incomplete)),
        ("Dezember 2026", &de, Err(DateError::Incomplete)),
        ("9.12.2026 x", &de, at(10)),
        ("1.2.3.4", &de, at(6)),
        ("Foo 9, 2026", &en, at(0)),
        ("Dec Dec 9, 2026", &en, at(4)),
        ("Dec 9, 2026, 7", &en, at(13)),
        ("Thursday, December 9, 2026", &en, Err(DateError::Weekday)),
        ("1.1.1000000", &de, Err(DateError::YearRange)),
        ("2026-12-09T24:00", &de, Err(DateError::NoSuchTime)),
        ("2026-12-09T14:60", &de, Err(DateError::NoSuchTime)),
        ("2026-12-09T14:30+24:00", &de, Err(DateError::NoSuchTime)),
        ("2026-12-09T14", &de, at(13)),
        ("2026-12-09T14:30 x", &de, at(16)),
        ("2026-12-09T14:30.", &de, at(16)),
        ("2026-12-09T14:30:05.", &de, at(20)),
        ("2026-12-09T14:30.5", &de, at(16)),
        ("20261209T1430.5", &de, at(13)),
        ("08:15:30", &en, at(2)),
        ("10:11:12", &de, at(2)),
        ("-0044-03-15", &de, at(0)),
        ("\u{2013}0044-03-15", &de, at(0)),
        ("\u{2010}0044-03-15", &de, at(0)),
        ("15.03.\u{2014}0044", &de, at(6)),
        ("15.03.-0044", &de, at(6)),
        ("Mar 15, -44", &en, at(8)),
        (" \u{2212}9.12.2026", &de, at(1)),
        ("9+12+2026", &de, at(1)),
        ("2026年年年年年12月9日", &ja, at(4 + 3 * PIECES)),
    ] {
        assert_eq!(parse_date(text, loc, opts()), want, "{text}");
    }
}

/// An import column's order, through the public function.
#[test]
fn an_import_picks_its_order() {
    assert_eq!(
        detect_order(&["01.02.2026", "13.02.2026", "28.02.2026"]),
        Some(DateOrder::DayMonthYear)
    );
    assert_eq!(detect_order(&["٠١/١٣/٢٠٢٦"]), Some(DateOrder::MonthDayYear));
    assert_eq!(detect_order(&["01.02.2026"]), None);
    assert_eq!(detect_order(&["08:15:30", "13:45:10"]), None);
    assert_eq!(
        detect_order(&["Date: 13/2/2026"]),
        Some(DateOrder::DayMonthYear)
    );
    assert_eq!(
        detect_order(&["13.02.2026 08:15", "08:15:30"]),
        Some(DateOrder::DayMonthYear)
    );
}

/// A small generator for the property test: the same inputs every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Imported text is untrusted: no input panics, and none allocates.
/// Arbitrary bytes read as lossy UTF-8; text built from every kind of
/// Unicode digit, the separators, bidi marks, letters, names and ISO's
/// marks; and inputs of a megabyte. Every parse, and the order detection
/// on the same text, counts 0 allocations.
#[test]
fn no_input_panics_or_allocates() {
    let start = Snapshot::now();
    drop(std::hint::black_box(Box::new(7_u64)));
    let boxed = Snapshot::now().since(start);
    assert_eq!((boxed.allocs(), boxed.deallocs()), (1, 1), "control");

    let ascii = Locale::ascii();
    let named = ["de_DE", "en_US", "ar_EG", "ja_JP", "ru_RU", "th_TH"].map(locale);
    let locales: Vec<&Locale> = named.iter().chain([&*ascii]).collect();
    let digits: Vec<char> = (0..=0x10_ffff_u32)
        .filter_map(char::from_u32)
        .filter(|c| c.is_numeric())
        .collect();
    let pieces = [
        ".",
        "/",
        "-",
        ":",
        ",",
        " ",
        "\u{a0}",
        "\u{202f}",
        "\u{200e}",
        "\u{200f}",
        "\u{61c}",
        "T",
        "Z",
        "+",
        "\u{2212}",
        "Dez.",
        "December",
        "декабря",
        "г.",
        "de",
        "年",
        "月",
        "日",
        "\u{e000}",
        "\u{fffd}",
        "e\u{301}",
        "ß",
    ];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut inputs = Vec::new();
    for _ in 0..4_000 {
        let len = rng.below(48);
        let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        inputs.push(String::from_utf8_lossy(&bytes).into_owned());
    }
    for _ in 0..8_000 {
        let mut text = String::new();
        for _ in 0..rng.below(24) {
            match rng.below(3) {
                0 => text.push(digits[rng.below(digits.len())]),
                1 => text.push(char::from(b'0' + rng.below(10) as u8)),
                _ => text.push_str(pieces[rng.below(pieces.len())]),
            }
        }
        inputs.push(text);
    }
    // Twelve words of four one-character literals each: the most cutting
    // a parse can be made to do; and twelve as long as a word may be.
    inputs.push(["年年年年"; 12].join(" "));
    let word = "年".repeat(42);
    inputs.push([word.as_str(); 12].join(" "));
    for unit in ["1", "a", "1.", " ", "\u{200f}", "١", "Dez", "2026-12-09T"] {
        inputs.push(unit.repeat(1 << 20 >> unit.len().ilog2()));
    }

    let mut parsed = 0_usize;
    for &loc in &locales {
        for text in &inputs {
            let before = Snapshot::now();
            let result = parse_date(text, loc, opts());
            let order = detect_order(&[text.as_str()]);
            let spent = Snapshot::now().since(before);
            assert_eq!(
                spent.allocs(),
                0,
                "{} bytes: {result:?} {order:?}",
                text.len()
            );
            parsed += usize::from(result.is_ok());
        }
    }
    // The generator reaches real dates too.
    assert!(parsed > 0);
}

/// A long input stops at its thirteenth part: what lies past it is never
/// read, so a megabyte of parts costs no more than a short date; and a
/// word longer than any date holds stops it at once.
#[test]
fn a_long_input_stops_at_its_thirteenth_part() {
    let de = locale("de_DE");
    let text = "1.".repeat(1 << 19);
    let thirteenth = 2 * DATE_TOKENS_MAX as u16;
    assert_eq!(
        parse_date(&text, &de, opts()),
        Err(DateError::Character { at: thirteenth })
    );
    // A word past the longest a date holds is no date, from its start.
    let word = format!("9. {}", "x".repeat(DATE_WORD_MAX + 1));
    assert_eq!(
        parse_date(&word, &de, opts()),
        Err(DateError::Character { at: 3 })
    );
    let longest = format!("9. {} 2026", "x".repeat(DATE_WORD_MAX));
    assert_eq!(
        parse_date(&longest, &de, opts()),
        Err(DateError::Character { at: 3 })
    );
    // `Dez` and combining marks folds to `Dez`: a name up to the cap, no
    // date past it.
    let marks = |n| format!("9. Dez{} 2026", "\u{301}".repeat(n));
    assert_eq!(3 + 2 * 62, DATE_WORD_MAX - 1);
    assert_eq!(reads(&marks(62), &de), Ok(day(2026, 12, 9)));
    assert_eq!(reads(&marks(63), &de), Err(DateError::Character { at: 3 }));
    // A word of exactly the cap is read: `Juni` and 62 marks, 128 bytes.
    let june = format!("9. Juni{} 2026", "\u{301}".repeat(62));
    assert_eq!(4 + 2 * 62, DATE_WORD_MAX);
    assert_eq!(reads(&june, &de), Ok(day(2026, 6, 9)));
}
