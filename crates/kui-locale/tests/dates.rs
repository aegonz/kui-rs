//! Dates and times against the OS and against themselves (design note
//! §9): every fixture's date and time goldens reproduced byte for byte
//! (test 8, dates), the digit forms as figures (test 26), relative days
//! (test 27), and the patterns' fallbacks (test 11's compiler half).

use kui_locale::samples::{Civil, DATES, HELD_OUT_RANGES, RELATIVE_DAYS, RELATIVE_NAMED};
use kui_locale::testing::{FIXTURE_IDS, fixture, format_pattern};
use kui_locale::{
    CivilDate, CivilDateTime, DATE_PARTS_MAX, DATE_TEXT_MAX, DateForm, DateNameKind, DatePart,
    DateParts, Fallbacks, Locale, MAX_YEAR, RawFacts, Weekday, date, date_figure, date_parts,
    date_range, relative_day,
};

fn at(c: Civil) -> CivilDateTime {
    let date = CivilDate::new(c.year, c.month, c.day).unwrap();
    CivilDateTime::new(date, c.hour, c.minute, c.second, 0).unwrap()
}

fn day(year: i32, month: u8, day: u8) -> CivilDate {
    CivilDate::new(year, month, day).unwrap()
}

fn locale(id: &str) -> Locale {
    let (locale, fallbacks) = Locale::from_raw(&fixture(id).raw);
    assert!(fallbacks.is_empty(), "{id}: {fallbacks:?}");
    locale
}

/// `raw` with the pattern `key` set to `pattern`.
fn with_pattern(mut raw: RawFacts, key: &str, pattern: &str) -> RawFacts {
    let slot = raw.patterns.iter_mut().find(|(k, _)| k == key).unwrap();
    slot.1 = pattern.to_owned();
    raw
}

/// Test 8, dates: every fixture's `Locale::from_raw` writes the OS's
/// goldens for every date and time style and template at the 13 sample
/// dates, byte for byte, with no fallback taken: the forms through
/// [`date`] (and [`date_figure`] where it writes one), the templates no
/// form reads through the same compiler.
#[test]
fn goldens_match() {
    let (mut forms, mut templates, mut figures) = (0, 0, 0);
    for id in FIXTURE_IDS {
        let fixture = fixture(id);
        let locale = locale(id);
        let golden = |key: &str, i: usize| {
            let key = format!("{key}.{i}");
            fixture
                .goldens
                .get(&key)
                .unwrap_or_else(|| panic!("{id}: no {key}"))
                .clone()
        };
        for form in DateForm::ALL {
            for (i, &sample) in DATES.iter().enumerate() {
                let want = golden(form.key(), i);
                assert_eq!(
                    date(at(sample), form, &locale).as_str(),
                    want,
                    "{id}: {form:?} {i}"
                );
                forms += 1;
                if let Some(figure) = date_figure(at(sample), form, &locale) {
                    assert_eq!(figure.to_string(), want, "{id}: {form:?} {i} as a figure");
                    figures += 1;
                }
            }
        }
        let read = DateForm::ALL.map(DateForm::key);
        for (key, pattern) in &fixture.raw.patterns {
            if read.contains(&key.as_str()) {
                continue;
            }
            for (i, &sample) in DATES.iter().enumerate() {
                let words = format_pattern(pattern, at(sample), &locale).unwrap();
                assert_eq!(words.as_str(), golden(key, i), "{id}: {key} {i}");
                templates += 1;
            }
        }
    }
    // 22 fixtures × 13 dates × 12 forms, and the 8 templates and styles no
    // form reads (date-time short, the other templates).
    let fixtures = FIXTURE_IDS.len();
    assert_eq!(fixtures, 22);
    assert_eq!(forms, fixtures * 13 * 12);
    assert_eq!(templates, fixtures * 13 * 8);
    // Numeric dates and both times as figures, but where a letter or a
    // bidi mark sits between the numbers: ar_EG's and ar_SA's dates
    // (U+200F).
    assert!(figures > fixtures * 13 * 2, "{figures}");
}

/// `parts` written one after the other: each number in their digits, each
/// name read from `loc`.
fn written(parts: DateParts<'_>, loc: &Locale) -> String {
    let digits = parts.digits();
    let mut out = String::new();
    for part in parts {
        match part {
            DatePart::Number { value, min_digits } => {
                let ascii = format!("{value:0width$}", width = usize::from(min_digits));
                out.extend(ascii.bytes().map(|code| digits.char(code)));
            }
            DatePart::Name { list, index } => {
                let name = loc.date_name(list, index);
                assert!(!name.is_empty(), "{list:?} {index}");
                out.push_str(name);
            }
            DatePart::Literal(text) => out.push_str(text),
        }
    }
    out
}

/// A form's parts, written one after the other, are [`date`]'s text: every
/// fixture, form and sample date, and years whose text is longer or takes
/// another pattern (five and six digits, 1 BC, 44 BC); and as many as the
/// parts say they are.
#[test]
fn parts_write_what_date_writes() {
    let years = [1, 9, 99, 999, 10_000, 99_999, MAX_YEAR, 0, -43];
    let mut checked = 0;
    for id in FIXTURE_IDS {
        let locale = locale(id);
        let samples = (DATES.iter().map(|&sample| at(sample)))
            .chain(years.map(|year| CivilDateTime::new(day(year, 7, 4), 21, 5, 9, 0).unwrap()));
        for at in samples {
            for form in DateForm::ALL {
                let parts = date_parts(at, form, &locale);
                let len = parts.len();
                assert!(len <= DATE_PARTS_MAX);
                assert_eq!(parts.clone().count(), len, "{id}: {form:?} {at:?}");
                assert_eq!(
                    written(parts, &locale),
                    date(at, form, &locale).as_str(),
                    "{id}: {form:?} {at:?}"
                );
                checked += 1;
            }
        }
    }
    assert_eq!(checked, FIXTURE_IDS.len() * (13 + 9) * 12);
    // A year of twelve `y`s writes ten digits, as `date` does.
    let wide = Locale::from_raw(&with_pattern(fixture("en_US").raw, "tpl.y", "yyyyyyyyyyyy")).0;
    let at = CivilDateTime::new(day(2026, 7, 4), 0, 0, 0, 0).unwrap();
    let parts: Vec<_> = date_parts(at, DateForm::Year, &wide).collect();
    assert_eq!(
        parts,
        [DatePart::Number {
            value: 2026,
            min_digits: 10
        }]
    );
    assert_eq!(date(at, DateForm::Year, &wide).as_str(), "0000002026");
}

/// A form that fell back to ISO 8601 gives ISO's parts, in ASCII digits:
/// a date, a time, a time with seconds, a date and time.
#[test]
fn parts_of_a_form_with_no_pattern_are_iso() {
    let mut raw = fixture("ar_EG").raw;
    for key in [
        "tpl.MMMd",
        "date.medium",
        "time.short",
        "time.medium",
        "datetime.medium",
    ] {
        raw = with_pattern(raw, key, "QQQQ");
    }
    let (locale, fallbacks) = Locale::from_raw(&raw);
    assert!(fallbacks.contains(Fallbacks::date(DateForm::MonthDay)));
    let iso = [
        (DateForm::MonthDay, "2026-03-14", "-0043-03-14"),
        (DateForm::Time, "09:05", "09:05"),
        (DateForm::TimeSeconds, "09:05:07", "09:05:07"),
        (DateForm::DateTime, "2026-03-14 09:05", "-0043-03-14 09:05"),
    ];
    for (form, now, bc) in iso {
        for (year, want) in [(2026, now), (-43, bc)] {
            let at = CivilDateTime::new(day(year, 3, 14), 9, 5, 7, 0).unwrap();
            let parts = date_parts(at, form, &locale);
            assert!(parts.digits().is_latin());
            assert_eq!(parts.len(), parts.clone().count(), "{form:?} {year}");
            let text = written(parts, &locale);
            assert_eq!(text, date(at, form, &locale).as_str());
            assert_eq!(text, want, "{form:?}");
        }
    }
}

/// A year whose text no longer fits its form's (a pattern that fills
/// [`DATE_TEXT_MAX`] with a four-digit year) gives the medium date's
/// parts, as [`date`] writes it, and ISO 8601's when the medium date does
/// not fit either; a date and time that does not fit goes to ISO 8601
/// at once, never to the medium date.
#[test]
fn parts_take_the_fallback_a_long_year_takes() {
    let filled = format!("'{}' y", "x".repeat(DATE_TEXT_MAX - 5));
    let base = with_pattern(fixture("de_DE").raw, "datetime.medium", &filled);
    let own = with_pattern(base, "tpl.MMMd", &filled);
    let neither = with_pattern(own.clone(), "date.medium", &filled);
    for (raw, month_day) in [(own, '0'), (neither, '1')] {
        let (locale, fallbacks) = Locale::from_raw(&raw);
        assert!(fallbacks.is_empty(), "{fallbacks:?}");
        for (form, long) in [(DateForm::MonthDay, month_day), (DateForm::DateTime, '1')] {
            for (year, first) in [(2026, 'x'), (10_000, long)] {
                let at = CivilDateTime::new(day(year, 7, 4), 9, 5, 0, 0).unwrap();
                let text = written(date_parts(at, form, &locale), &locale);
                assert_eq!(text, date(at, form, &locale).as_str());
                assert_eq!(text.chars().next(), Some(first), "{form:?} {year}: {text}");
            }
        }
    }
}

/// A pattern's text is counted in bytes, as [`date`] writes it: ar_EG's
/// Arabic-Indic digits take two bytes each, so the year 10,000 after a
/// literal of 117 bytes and a space fills [`DATE_TEXT_MAX`], and after one
/// of 118 it does not fit and the parts take the medium date, as [`date`]
/// does. A year of four digits fits after both, so the pattern itself is
/// taken when the locale is made.
#[test]
fn parts_count_a_pattern_s_bytes() {
    let at = CivilDateTime::new(day(10_000, 7, 4), 9, 5, 0, 0).unwrap();
    for (literal, fits) in [(DATE_TEXT_MAX - 11, true), (DATE_TEXT_MAX - 10, false)] {
        let filled = format!("'{}' y", "x".repeat(literal));
        let raw = with_pattern(fixture("ar_EG").raw, "tpl.MMMd", &filled);
        let (locale, fallbacks) = Locale::from_raw(&raw);
        assert!(fallbacks.is_empty(), "{fallbacks:?}");
        let text = written(date_parts(at, DateForm::MonthDay, &locale), &locale);
        assert_eq!(text, date(at, DateForm::MonthDay, &locale).as_str());
        assert_eq!(text.starts_with('x'), fits, "{literal}: {text}");
        assert_eq!(text.len() == DATE_TEXT_MAX, fits, "{literal}: {text}");
    }
}

/// The chart's forms, piece by piece: en_US's month before the day, de_DE's
/// after it, ja_JP's year and month as numbers, a weekday alone, a time's
/// day period, an era short and long; each name list holds its count of
/// names.
#[test]
fn parts_in_the_locales_order() {
    let thursday = CivilDateTime::new(day(2026, 1, 15), 9, 5, 0, 0).unwrap();
    let shape = |locale: &Locale, at, form| {
        (date_parts(at, form, locale))
            .map(|part| match part {
                DatePart::Number { value, min_digits } => format!("{value}/{min_digits}"),
                DatePart::Name { list, index } => {
                    assert_eq!(locale.date_name(list, list.count()), "");
                    assert!(
                        (0..list.count()).all(|i| !locale.date_name(list, i).is_empty()),
                        "{list:?}"
                    );
                    let kind = match list.kind() {
                        DateNameKind::Month => "month",
                        DateNameKind::Weekday => "weekday",
                        DateNameKind::Era => "era",
                        DateNameKind::DayPeriod => "period",
                        _ => "other",
                    };
                    format!("{kind} {index} {}", locale.date_name(list, index))
                }
                DatePart::Literal(text) => format!("[{text}]"),
            })
            .collect::<Vec<_>>()
    };
    let at = |id: &str, form| shape(&locale(id), thursday, form);
    assert_eq!(
        at("en_US", DateForm::MonthDay),
        ["month 0 Jan", "[ ]", "15/1"]
    );
    assert_eq!(
        at("de_DE", DateForm::MonthDay),
        ["15/1", "[. ]", "month 0 Jan."]
    );
    assert_eq!(
        at("ja_JP", DateForm::YearMonth),
        ["2026/1", "[年]", "1/1", "[月]"]
    );
    assert_eq!(at("en_US", DateForm::WeekdayShort), ["weekday 4 Thu"]);
    assert_eq!(
        at("en_US", DateForm::Medium),
        ["month 0 Jan", "[ ]", "15/1", "[, ]", "2026/1"]
    );
    assert_eq!(
        at("en_US", DateForm::Time),
        ["9/1", "[:]", "5/2", "[\u{202f}]", "period 0 AM"]
    );
    let bc = CivilDateTime::new(day(-43, 3, 15), 0, 0, 0, 0).unwrap();
    for (pattern, era) in [("y G", "era 0 BC"), ("y GGGG", "era 0 Before Christ")] {
        let raw = with_pattern(fixture("en_US").raw, "tpl.y", pattern);
        let locale = Locale::from_raw(&raw).0;
        assert_eq!(shape(&locale, bc, DateForm::Year), ["44/1", "[ ]", era]);
    }
}

/// Test 26: a time is a figure, its day period an affix: en_US writes
/// `3:04` + NNBSP + `PM`, ko puts `오후 ` in front, fi writes `14.44`; a
/// letter between the numbers (`HH 'h' mm`, made with the builder:
/// fr_CA's short time is `HH:mm` on macOS 27.2) or a form with names has
/// no figure, and [`date`] writes it.
#[test]
fn time_figures() {
    let afternoon = CivilDateTime::new(day(2026, 12, 15), 15, 4, 9, 0).unwrap();
    let parts = |id: &str, form| {
        let figure = date_figure(afternoon, form, &locale(id)).unwrap();
        let body = String::from_utf8(figure.body().to_vec()).unwrap();
        [figure.prefix().to_owned(), body, figure.suffix().to_owned()]
    };
    assert_eq!(parts("en_US", DateForm::Time), ["", "3:04", "\u{202f}PM"]);
    assert_eq!(
        parts("en_US", DateForm::TimeSeconds),
        ["", "3:04:09", "\u{202f}PM"]
    );
    assert_eq!(parts("ko_KR", DateForm::Time), ["오후 ", "3:04", ""]);
    assert_eq!(parts("fi_FI", DateForm::Time), ["", "15.04", ""]);
    assert_eq!(parts("de_DE", DateForm::Numeric), ["", "15.12.26", ""]);
    assert_eq!(parts("ja_JP", DateForm::Numeric), ["", "2026/12/15", ""]);
    // ar_EG's times: Arabic-Indic digits from ASCII codes, its period after.
    let ar = date_figure(afternoon, DateForm::Time, &locale("ar_EG")).unwrap();
    assert_eq!(ar.body(), b"3:04");
    assert_eq!(ar.to_string(), "٣:٠٤\u{a0}م");
    // No figure: a bidi mark between the numbers, names, other forms.
    assert_eq!(
        date_figure(afternoon, DateForm::Numeric, &locale("ar_EG")),
        None
    );
    for form in [DateForm::Medium, DateForm::DateTime, DateForm::WeekdayShort] {
        assert_eq!(
            date_figure(afternoon, form, &locale("en_US")),
            None,
            "{form:?}"
        );
    }
    // A letter literal between the numbers.
    let raw = with_pattern(fixture("fr_CA").raw, "time.short", "HH 'h' mm");
    let (fr_ca, taken) = Locale::from_raw(&raw);
    assert!(taken.is_empty());
    assert_eq!(date_figure(afternoon, DateForm::Time, &fr_ca), None);
    assert_eq!(date(afternoon, DateForm::Time, &fr_ca).as_str(), "15 h 04");
    // A mark outside the alphabet (`,` reads as grouping in a body).
    let raw = with_pattern(fixture("en_US").raw, "time.short", "HH,mm");
    let (comma, _) = Locale::from_raw(&raw);
    assert_eq!(date_figure(afternoon, DateForm::Time, &comma), None);
    assert_eq!(date(afternoon, DateForm::Time, &comma).as_str(), "15,04");
    // The period between the numbers.
    let raw = with_pattern(fixture("en_US").raw, "time.short", "h a mm");
    let (odd, _) = Locale::from_raw(&raw);
    assert_eq!(date_figure(afternoon, DateForm::Time, &odd), None);
    assert_eq!(date(afternoon, DateForm::Time, &odd).as_str(), "3 PM 04");
}

/// Test 27: named days where the OS gave them, numbers to 30 days, `None`
/// past; across local midnight, the local day counts.
#[test]
fn relative_days() {
    let today = day(2026, 12, 15);
    let en = locale("en_US");
    let words = |offset: i64, loc: &Locale| {
        let day = CivilDate::from_days(today.days() + offset).unwrap();
        relative_day(day, today, loc).map(|w| w.as_str().to_owned())
    };
    assert_eq!(words(-1, &en).as_deref(), Some("Yesterday"));
    assert_eq!(words(0, &en).as_deref(), Some("Today"));
    assert_eq!(words(1, &en).as_deref(), Some("Tomorrow"));
    assert_eq!(words(-2, &en).as_deref(), Some("2 days ago"));
    assert_eq!(words(3, &en).as_deref(), Some("In 3 days"));
    assert_eq!(words(-30, &en).as_deref(), Some("30 days ago"));
    assert_eq!(words(30, &en).as_deref(), Some("In 30 days"));
    assert_eq!(words(31, &en), None);
    assert_eq!(words(-31, &en), None);
    assert_eq!(words(100_000, &en), None);
    // Every fixture's words, as the OS wrote them: the named ones to two
    // days, the numeric ones past.
    let mut named = 0;
    for id in FIXTURE_IDS {
        let raw = fixture(id).raw;
        let loc = locale(id);
        let find = |list: &[(i8, String)], day: i8| {
            (list.iter().find(|(d, t)| *d == day && !t.is_empty())).map(|(_, t)| t.clone())
        };
        for day in -31..=31_i8 {
            let near = RELATIVE_NAMED.contains(&day);
            let want = (near.then(|| find(&raw.relative_named, day)).flatten()).or_else(|| {
                RELATIVE_DAYS
                    .contains(&day)
                    .then(|| find(&raw.relative_numeric, day))
                    .flatten()
            });
            named += usize::from(near && want.is_some());
            assert_eq!(words(i64::from(day), &loc), want, "{id}: {day}");
        }
    }
    assert_eq!(named, FIXTURE_IDS.len() * 5);
    // Five hours west of UTC, 23:30 on the 14th is the 15th in UTC: the
    // local day before today.
    let offset = -5 * 3_600;
    let utc =
        |d: CivilDate, h: i64, m: i64| (d.days() * 86_400 + h * 3_600 + m * 60) * 1_000_000_000;
    let now = CivilDateTime::from_unix_ns(utc(today, 17, 0), offset);
    assert_eq!(now.date(), today);
    let late = CivilDateTime::from_unix_ns(utc(today, 4, 30), offset);
    assert_eq!(late.date(), day(2026, 12, 14));
    assert_eq!(
        relative_day(late.date(), now.date(), &en).unwrap().as_str(),
        "Yesterday"
    );
    // A minute after local midnight is today.
    let early = CivilDateTime::from_unix_ns(utc(today, 5, 1), offset);
    assert_eq!(
        relative_day(early.date(), now.date(), &en)
            .unwrap()
            .as_str(),
        "Today"
    );
    // A locale with no words: the caller shows the date.
    let mut raw = fixture("en_US").raw;
    raw.relative_named.clear();
    raw.relative_numeric.clear();
    let (bare, _) = Locale::from_raw(&raw);
    assert_eq!(words(0, &bare), None);
    assert_eq!(words(-1, &bare), None);
}

/// The facts a date picker and a clock read.
#[test]
fn week_and_clock_facts() {
    let facts = |id: &str| {
        let loc = locale(id);
        (
            loc.first_weekday(),
            loc.min_days_in_first_week(),
            loc.hour12(),
        )
    };
    assert_eq!(facts("en_US"), (Weekday::Sunday, 1, true));
    assert_eq!(facts("de_DE"), (Weekday::Monday, 4, false));
    assert_eq!(facts("ar_EG"), (Weekday::Saturday, 1, true));
    assert_eq!(facts("ko_KR"), (Weekday::Sunday, 1, true));
    assert!(!facts("fi_FI").2);
    // `ascii`: ISO 8601's week and digits, the 24-hour clock, English.
    let ascii = Locale::ascii();
    assert_eq!(
        (
            ascii.first_weekday(),
            ascii.min_days_in_first_week(),
            ascii.hour12()
        ),
        (Weekday::Monday, 4, false)
    );
    let at = at(DATES[0]);
    let write = |form| date(at, form, &ascii).as_str().to_owned();
    assert_eq!(write(DateForm::Numeric), "2026-01-15");
    assert_eq!(write(DateForm::Full), "Thursday, 15 January 2026");
    assert_eq!(write(DateForm::TimeSeconds), "09:05:07");
    assert_eq!(write(DateForm::DateTime), "15 Jan 2026, 09:05");
    assert_eq!(
        relative_day(at.date(), at.date(), &ascii).unwrap().as_str(),
        "Today"
    );
}

/// Test 11, the compiler's half: a flexible day period becomes AM or PM,
/// or the 24-hour clock with none; a week field is dropped; a 12-hour
/// clock never loses its period; a pattern that does not compile takes
/// the medium date, then ISO 8601; a date too long for `DateText` takes the
/// medium date. Each is reported.
#[test]
fn pattern_fallbacks() {
    let en = fixture("en_US").raw;
    let morning = CivilDateTime::new(day(2026, 1, 15), 3, 0, 0, 0).unwrap();
    let afternoon = CivilDateTime::new(day(2026, 1, 15), 15, 0, 0, 0).unwrap();
    let both =
        |loc: &Locale| [morning, afternoon].map(|at| date(at, DateForm::Time, loc).to_string());

    let (flexible, taken) = Locale::from_raw(&with_pattern(en.clone(), "time.short", "h:mm B"));
    assert_eq!(taken, Fallbacks::DAY_PERIOD);
    assert_eq!(both(&flexible), ["3:00 AM", "3:00 PM"]);

    let mut periodless = with_pattern(en.clone(), "time.short", "h:mm B");
    periodless.am.clear();
    periodless.pm.clear();
    let (periodless, taken) = Locale::from_raw(&periodless);
    assert!(taken.contains(Fallbacks::DAY_PERIOD), "{taken:?}");
    assert_eq!(both(&periodless), ["3:00", "15:00"]);
    assert!(!periodless.hour12());

    // Never `3:00` for both 03:00 and 15:00.
    let (twelve, taken) = Locale::from_raw(&with_pattern(en.clone(), "time.short", "h:mm"));
    assert_eq!(taken, Fallbacks::DAY_PERIOD);
    assert_eq!(both(&twelve), ["3:00", "15:00"]);

    let raw = with_pattern(en.clone(), "date.full", "EEEE, MMMM d, y 'week' w");
    let (week, taken) = Locale::from_raw(&raw);
    assert_eq!(taken, Fallbacks::FIELD);
    assert_eq!(
        date(morning, DateForm::Full, &week).as_str(),
        "Thursday, January 15, 2026"
    );

    // A form whose pattern does not compile: the medium date.
    let (refused, taken) = Locale::from_raw(&with_pattern(en.clone(), "tpl.MMMd", "QQQQ"));
    assert_eq!(taken, Fallbacks::date(DateForm::MonthDay));
    assert_eq!(
        date(morning, DateForm::MonthDay, &refused).as_str(),
        "Jan 15, 2026"
    );
    // The medium date too: ISO 8601; a time: ISO 8601's time.
    let mut raw = with_pattern(en.clone(), "date.full", "");
    raw = with_pattern(raw, "date.medium", "w");
    raw = with_pattern(raw, "time.medium", "zzzz");
    let (iso, taken) = Locale::from_raw(&raw);
    assert_eq!(
        taken.date_forms().collect::<Vec<_>>(),
        [DateForm::Medium, DateForm::Full, DateForm::TimeSeconds]
    );
    assert_eq!(date(morning, DateForm::Full, &iso).as_str(), "2026-01-15");
    assert_eq!(
        date(afternoon, DateForm::TimeSeconds, &iso).as_str(),
        "15:00:00"
    );
    // Missing month names: the forms that name them fall back.
    let mut raw = en.clone();
    raw.months_short.pop();
    let (short, taken) = Locale::from_raw(&raw);
    assert_eq!(
        taken.date_forms().collect::<Vec<_>>(),
        [
            DateForm::Medium,
            DateForm::MonthDay,
            DateForm::YearMonth,
            DateForm::DateTime
        ]
    );
    assert_eq!(
        date(morning, DateForm::MonthDay, &short).as_str(),
        "2026-01-15"
    );
    assert_eq!(
        date(morning, DateForm::Long, &short).as_str(),
        "January 15, 2026"
    );

    // Too long for `DateText`: the medium date, chosen when the locale is
    // made and reported; never cut.
    let long = format!("EEEE '{}' MMMM d, y", "x".repeat(110));
    let (long, taken) = Locale::from_raw(&with_pattern(en, "date.full", &long));
    assert_eq!(taken, Fallbacks::date(DateForm::Full));
    assert_eq!(
        date(morning, DateForm::Full, &long).as_str(),
        "Jan 15, 2026"
    );
    let words = date(morning, DateForm::Long, &long);
    assert_eq!(words.as_str(), "January 15, 2026");
}

/// A form whose widest output would not fit `DateText` is replaced once, when
/// the locale is made, and the report names it: every date then takes the
/// medium form, the short months too, so a column never mixes two forms.
/// At the bound the form is kept and its widest date fills `DateText`; a
/// year past 9999 that does not fit takes the medium date at run time,
/// then ISO 8601.
#[test]
fn a_form_too_wide_for_words_falls_back_once() {
    let en = fixture("en_US").raw;
    let widest = en.months.iter().map(String::len).max().unwrap();
    let september = en.months[8].len();
    assert_eq!(september, widest, "September is en's longest month");
    // `'pad' MMMM d, y`: the pad and a space, the month, a space, two
    // digits, a comma and a space, four digits.
    let room = DATE_TEXT_MAX - (1 + widest + 1 + 2 + 2 + 4);
    let long = |pad: usize| format!("'{}' MMMM d, y", "x".repeat(pad));
    let at =
        |year, month, day_of: u8| CivilDateTime::new(day(year, month, day_of), 9, 0, 0, 0).unwrap();

    let (kept, taken) = Locale::from_raw(&with_pattern(en.clone(), "date.long", &long(room)));
    assert!(taken.is_empty(), "{taken:?}");
    let full = date(at(2026, 9, 30), DateForm::Long, &kept);
    assert_eq!(full.len(), DATE_TEXT_MAX);
    assert!(full.as_str().ends_with(" September 30, 2026"), "{full}");

    let (narrow, taken) = Locale::from_raw(&with_pattern(en.clone(), "date.long", &long(room + 1)));
    assert_eq!(taken, Fallbacks::date(DateForm::Long));
    assert_eq!(
        date(at(2026, 5, 1), DateForm::Long, &narrow).as_str(),
        "May 1, 2026"
    );
    assert_eq!(
        date(at(2026, 9, 30), DateForm::Long, &narrow).as_str(),
        "Sep 30, 2026"
    );

    // Years past 9999, written at run time: the medium date, then ISO.
    assert_eq!(
        date(at(12_026, 9, 30), DateForm::Long, &kept).as_str(),
        "Sep 30, 12026"
    );
    let short = en.months_short.iter().map(String::len).max().unwrap();
    assert_eq!(en.months_short[8].len(), short);
    // `MMM d, y 'pad'`: the month, a space, two digits, a comma and a
    // space, four digits, a space and the pad.
    let medium = format!("MMM d, y '{}'", "x".repeat(DATE_TEXT_MAX - (short + 10)));
    let raw = with_pattern(en.clone(), "date.long", &long(room));
    let (both, taken) = Locale::from_raw(&with_pattern(raw, "date.medium", &medium));
    assert!(taken.is_empty(), "{taken:?}");
    assert_eq!(
        date(at(2026, 9, 30), DateForm::Medium, &both).len(),
        DATE_TEXT_MAX
    );
    assert_eq!(
        date(at(12_026, 9, 30), DateForm::Long, &both).as_str(),
        "12026-09-30"
    );
}

/// A form none of whose patterns compiles is written in ISO 8601 at write
/// time: ASCII digits whatever the locale's, the astronomical year (44 BC
/// is -0043), and no figure. The locale's other forms keep its digits.
#[test]
fn the_iso_fallback_is_iso_8601() {
    let mut raw = fixture("ar_EG").raw;
    for key in ["date.short", "date.medium", "time.short"] {
        raw = with_pattern(raw, key, "w");
    }
    let (iso, taken) = Locale::from_raw(&raw);
    assert_eq!(
        taken,
        Fallbacks::date(DateForm::Numeric)
            | Fallbacks::date(DateForm::Medium)
            | Fallbacks::date(DateForm::Time)
    );
    let at = CivilDateTime::new(day(2026, 1, 15), 15, 4, 0, 0).unwrap();
    assert_eq!(date(at, DateForm::Numeric, &iso).as_str(), "2026-01-15");
    assert_eq!(date(at, DateForm::Medium, &iso).as_str(), "2026-01-15");
    assert_eq!(date(at, DateForm::Time, &iso).as_str(), "15:04");
    assert_eq!(date_figure(at, DateForm::Numeric, &iso), None);
    assert_eq!(date_figure(at, DateForm::Time, &iso), None);
    let ides = CivilDateTime::new(day(-43, 3, 15), 0, 0, 0, 0).unwrap();
    assert_eq!(date(ides, DateForm::Numeric, &iso).as_str(), "-0043-03-15");
    let long = date(at, DateForm::Long, &iso);
    assert!(long.as_str().contains('\u{662}'), "{long}");
    assert_eq!(
        date_figure(at, DateForm::TimeSeconds, &iso)
            .unwrap()
            .to_string(),
        "\u{663}:\u{660}\u{664}:\u{660}\u{660}\u{a0}\u{645}"
    );
}

/// Fractions of a second: `S` to `SSS` write the leading digits, padded,
/// not rounded.
#[test]
fn fractions_of_a_second() {
    let en = locale("en_US");
    let write = |nanos, pattern| {
        let at = CivilDateTime::new(day(2026, 1, 15), 9, 5, 7, nanos).unwrap();
        format_pattern(pattern, at, &en).unwrap().to_string()
    };
    assert_eq!(write(123_456_789, "ss.SSS"), "07.123");
    assert_eq!(write(123_456_789, "ss.SS"), "07.12");
    assert_eq!(write(987_654_321, "ss.S"), "07.9");
    assert_eq!(write(5_000_000, "ss.SSS"), "07.005");
}

/// Years outside four digits, before Christ, and the era.
#[test]
fn years_and_eras() {
    let en = fixture("en_US").raw;
    let (era, _) = Locale::from_raw(&with_pattern(en, "date.long", "MMMM d, y G"));
    let write = |y| {
        let at = CivilDateTime::new(day(y, 3, 1), 0, 0, 0, 0).unwrap();
        date(at, DateForm::Long, &era).to_string()
    };
    assert_eq!(write(2026), "March 1, 2026 AD");
    assert_eq!(write(1), "March 1, 1 AD");
    assert_eq!(write(0), "March 1, 1 BC");
    assert_eq!(write(-43), "March 1, 44 BC");
    assert_eq!(write(123_456), "March 1, 123456 AD");
    let at = CivilDateTime::new(day(5, 3, 1), 0, 0, 0, 0).unwrap();
    assert_eq!(
        date(at, DateForm::Numeric, &locale("en_US")).as_str(),
        "3/1/05"
    );
    assert_eq!(
        date(at, DateForm::Numeric, &Locale::ascii()).as_str(),
        "0005-03-01"
    );
}

/// Each date and time form's fallback can be forced (the host's
/// self-check, when the OS writes a form otherwise) and is reported by
/// name: a forced form skips its own pattern, so a date takes the medium
/// date's, the medium date itself and a time ISO 8601's. The other forms
/// keep theirs. A forced medium date is skipped by every date form: with
/// every form forced, each is ISO 8601's.
#[test]
fn a_date_form_can_be_forced() {
    let en = fixture("en_US").raw;
    let at = CivilDateTime::new(day(2026, 1, 15), 15, 4, 0, 0).unwrap();
    let force = Fallbacks::date(DateForm::Long) | Fallbacks::date(DateForm::Time);
    let (forced, taken) = Locale::from_raw_with(&en, force);
    assert_eq!(taken, force);
    assert_eq!(taken.names().collect::<Vec<_>>(), ["long date", "time"]);
    // The time is ISO 8601's: 24-hour, and no figure.
    assert!(!forced.hour12());
    assert_eq!(date_figure(at, DateForm::Time, &forced), None);
    assert_eq!(date(at, DateForm::Long, &forced).as_str(), "Jan 15, 2026");
    assert_eq!(date(at, DateForm::Time, &forced).as_str(), "15:04");
    assert_eq!(
        date(at, DateForm::Full, &forced).as_str(),
        "Thursday, January 15, 2026"
    );
    assert_eq!(
        date(at, DateForm::TimeSeconds, &forced).as_str(),
        "3:04:00\u{202f}PM"
    );

    // Past 9999 at run time: the forced long date is the medium date's.
    let later = CivilDateTime::new(day(12_026, 1, 15), 15, 4, 0, 0).unwrap();
    assert_eq!(
        date(later, DateForm::Long, &forced).as_str(),
        "Jan 15, 12026"
    );

    let (medium, taken) = Locale::from_raw_with(&en, Fallbacks::date(DateForm::Medium));
    assert_eq!(taken, Fallbacks::date(DateForm::Medium));
    assert_eq!(date(at, DateForm::Medium, &medium).as_str(), "2026-01-15");
    assert_eq!(
        date(later, DateForm::Medium, &medium).as_str(),
        "12026-01-15"
    );
    assert_eq!(
        date(at, DateForm::Long, &medium).as_str(),
        "January 15, 2026"
    );
    let both = Fallbacks::date(DateForm::Medium) | Fallbacks::date(DateForm::Long);
    let (both, _) = Locale::from_raw_with(&en, both);
    assert_eq!(date(at, DateForm::Long, &both).as_str(), "2026-01-15");

    let (every, taken) = Locale::from_raw_with(&en, Fallbacks::DATES);
    assert_eq!(taken, Fallbacks::DATES);
    assert_eq!(taken.date_forms().collect::<Vec<_>>(), DateForm::ALL);
    assert_eq!(date(at, DateForm::Full, &every).as_str(), "2026-01-15");
    assert_eq!(date(at, DateForm::Medium, &every).as_str(), "2026-01-15");
    assert_eq!(
        date(at, DateForm::DateTime, &every).as_str(),
        "2026-01-15 15:04"
    );
}

/// The forced and reported date fallbacks beside the others: each form's
/// name for the log, in `DateForm::ALL`'s order; a form that fell back by
/// itself and is forced too is reported once; a number style forced with
/// a date form; the day period and date field fallbacks, reported only,
/// not taken from `force`; and a locale with its own digits, whose forced
/// numeric date is its medium date in them and its forced medium date
/// ISO 8601 in ASCII.
#[test]
fn forced_date_fallbacks_beside_the_others() {
    assert_eq!(
        Fallbacks::DATES.names().collect::<Vec<_>>(),
        [
            "numeric date",
            "medium date",
            "long date",
            "full date",
            "month and day",
            "month and year",
            "year",
            "short weekday",
            "weekday",
            "time",
            "time with seconds",
            "date and time",
        ]
    );
    let one = Fallbacks::date(DateForm::Year);
    assert!(Fallbacks::DATES.contains(one) && one.intersects(Fallbacks::DATES));
    assert!(!one.contains(Fallbacks::DATES));
    assert!(!one.intersects(Fallbacks::date(DateForm::Time) | Fallbacks::FIELD));

    let en = fixture("en_US").raw;
    let refused = with_pattern(en.clone(), "tpl.MMMd", "QQQQ");
    let month_day = Fallbacks::date(DateForm::MonthDay);
    assert_eq!(Locale::from_raw_with(&refused, month_day).1, month_day);
    let force = one | Fallbacks::ACCOUNTING;
    assert_eq!(Locale::from_raw_with(&en, force).1, force);
    let reported = Fallbacks::DAY_PERIOD | Fallbacks::FIELD;
    assert!(Locale::from_raw_with(&en, reported).1.is_empty());

    let ar = fixture("ar_EG").raw;
    let at = CivilDateTime::new(day(2026, 1, 15), 15, 4, 0, 0).unwrap();
    let (numeric, _) = Locale::from_raw_with(&ar, Fallbacks::date(DateForm::Numeric));
    assert_eq!(
        date(at, DateForm::Numeric, &numeric).as_str(),
        date(at, DateForm::Medium, &numeric).as_str()
    );
    assert!(
        date(at, DateForm::Numeric, &numeric)
            .as_str()
            .contains('\u{661}')
    );
    let (medium, _) = Locale::from_raw_with(&ar, Fallbacks::date(DateForm::Medium));
    assert_eq!(date(at, DateForm::Medium, &medium).as_str(), "2026-01-15");
}

/// Test 28, date ranges (design note §3.6, §9): every fixture's three
/// interval skeletons (`yMMMd`, `yMd`, `MMMd`) reproduce all 7 held-out
/// OS range goldens (462/462 byte for byte, including same-day index 3
/// via `tpl.<sk>`), `en_US@rg=dezzzz` keeps its own order distinct from
/// `en_DE`, broken or forced ranges report `Fallbacks::RANGES` and write
/// the en-dash fallback, `DateForm::Long` same-year fallback strips the
/// year across leading/trailing/suffix/era scripts, `DateForm::Year`
/// collapses same-year to the year alone, reversed dates (`a > b`)
/// preserve caller order without eliding, and BC / 5-digit years and
/// 128-byte overflows degrade cleanly.
#[test]
fn ranges() {
    let skeletons = [
        (DateForm::Medium, "yMMMd"),
        (DateForm::Numeric, "yMd"),
        (DateForm::MonthDay, "MMMd"),
    ];
    let mut checked = 0;
    for id in FIXTURE_IDS {
        let f = fixture(id);
        let loc = locale(id);
        for (form, skeleton) in skeletons {
            for (i, &(a, b)) in HELD_OUT_RANGES.iter().enumerate() {
                let key = format!("range.{skeleton}.{i}");
                let want = f
                    .goldens
                    .get(&key)
                    .unwrap_or_else(|| panic!("{id}: no {key}"));
                let got = date_range(
                    day(a.year, a.month, a.day),
                    day(b.year, b.month, b.day),
                    form,
                    &loc,
                );
                assert_eq!(
                    got.as_str(),
                    want,
                    "{id} {skeleton}.{i} ({form:?}) {a:?}..{b:?}"
                );
                checked += 1;
            }
        }
    }
    assert_eq!(checked, FIXTURE_IDS.len() * 3 * HELD_OUT_RANGES.len());

    // Region override vs language-region: `en_US@rg=dezzzz` follows US
    // English interval wording while `en_DE` follows European day-first order.
    let rg = locale("en_US@rg=dezzzz");
    let en_de = locale("en_DE");
    let a = day(2026, 3, 1);
    let b = day(2026, 3, 31);
    assert_ne!(
        date_range(a, b, DateForm::Medium, &rg).as_str(),
        date_range(a, b, DateForm::Medium, &en_de).as_str(),
    );
}

/// Range fallbacks: `Fallbacks::RANGES` naming, empty-ranges neutrality,
/// and short, corrupt, or forced samples falling back to `{start} – {end}`.
#[test]
fn range_fallbacks() {
    assert_eq!(
        Fallbacks::RANGES.names().collect::<Vec<_>>(),
        ["date ranges"]
    );
    let mut empty = fixture("en_US").raw;
    empty.ranges.clear();
    let (no_ranges, taken) = Locale::from_raw(&empty);
    assert_eq!(taken, Fallbacks::NONE);
    assert_eq!(
        date_range(
            day(2026, 3, 1),
            day(2026, 3, 31),
            DateForm::Medium,
            &no_ranges
        )
        .as_str(),
        "Mar 1 \u{2013} Mar 31, 2026"
    );

    let mut short = fixture("en_US").raw;
    short.ranges[0].1.truncate(2);
    let (short_loc, taken) = Locale::from_raw(&short);
    assert_eq!(taken, Fallbacks::RANGES);
    assert_eq!(
        date_range(
            day(2026, 3, 1),
            day(2026, 3, 31),
            DateForm::Medium,
            &short_loc
        )
        .as_str(),
        "Mar 1 \u{2013} Mar 31, 2026"
    );

    let mut corrupt = fixture("en_US").raw;
    corrupt.ranges[0].1[1] = "garbage not a date".to_owned();
    let (corrupt_loc, taken) = Locale::from_raw(&corrupt);
    assert_eq!(taken, Fallbacks::RANGES);
    assert_eq!(
        date_range(
            day(2026, 3, 1),
            day(2026, 3, 31),
            DateForm::Medium,
            &corrupt_loc
        )
        .as_str(),
        "Mar 1 \u{2013} Mar 31, 2026"
    );

    let (forced, taken) = Locale::from_raw_with(&fixture("en_US").raw, Fallbacks::RANGES);
    assert_eq!(taken, Fallbacks::RANGES);
    assert_eq!(
        date_range(day(2026, 3, 1), day(2026, 3, 31), DateForm::Medium, &forced).as_str(),
        "Mar 1 \u{2013} Mar 31, 2026"
    );
    // Forced `RANGES` drops recovered patterns for all three skeletons.
    assert_eq!(
        date_range(
            day(2026, 3, 1),
            day(2026, 3, 31),
            DateForm::MonthDay,
            &forced
        )
        .as_str(),
        "Mar 1 \u{2013} Mar 31"
    );
}

/// A recovered skeleton whose single-date template is missing or does not
/// compile keeps its arms: a range across days still writes the OS's
/// interval pattern, and a same-day range writes `date`'s own form, which
/// can differ from the OS's text (en_US's `tpl.yMd` writes the whole year,
/// its short date two digits), so `Fallbacks::RANGES` reports it. A refused
/// `tpl.MMMd` is the month-and-day form's own fallback and is reported as
/// that alone.
#[test]
fn a_range_skeleton_keeps_its_arms_when_its_template_fails() {
    let en = locale("en_US");
    let (a, b, c) = (day(2026, 3, 2), day(2026, 3, 9), day(2026, 4, 9));
    let midnight = |d: CivilDate| CivilDateTime::new(d, 0, 0, 0, 0).unwrap();
    let skeletons = [
        ("tpl.yMMMd", DateForm::Medium, Fallbacks::RANGES),
        ("tpl.yMd", DateForm::Numeric, Fallbacks::RANGES),
        (
            "tpl.MMMd",
            DateForm::MonthDay,
            Fallbacks::date(DateForm::MonthDay),
        ),
    ];
    for (key, own, reported) in skeletons {
        // Missing, empty, refused whole, and holding a field KUI does not
        // write: the month-and-day form keeps the rest of that last one and
        // reports the field.
        for template in [None, Some(""), Some("QQQQ"), Some("QQQQ d")] {
            let reported = if own == DateForm::MonthDay && template == Some("QQQQ d") {
                Fallbacks::FIELD
            } else {
                reported
            };
            let mut raw = fixture("en_US").raw;
            raw.patterns.retain(|(k, _)| k != key);
            if let Some(template) = template {
                raw.patterns.push((key.to_owned(), template.to_owned()));
            }
            let (loc, taken) = Locale::from_raw(&raw);
            assert_eq!(taken, reported, "{key} {template:?}");
            for (x, y) in [(a, b), (a, c)] {
                assert_eq!(
                    date_range(x, y, own, &loc).as_str(),
                    date_range(x, y, own, &en).as_str(),
                    "{key} {template:?}: {x:?}..{y:?} keeps the OS's arm"
                );
            }
            assert_eq!(
                date_range(a, a, own, &loc).as_str(),
                date(midnight(a), own, &loc).as_str(),
                "{key} {template:?}: a same-day range"
            );
            // The other skeletons are untouched.
            for form in [DateForm::Medium, DateForm::Numeric, DateForm::MonthDay] {
                for (x, y) in [(a, a), (a, b), (a, c)] {
                    if form != own {
                        assert_eq!(
                            date_range(x, y, form, &loc).as_str(),
                            date_range(x, y, form, &en).as_str(),
                            "{key} {template:?} {form:?}"
                        );
                    }
                }
            }
        }
    }
    // What the report is for: the one-day text is not the OS's.
    let mut raw = fixture("en_US").raw;
    raw.patterns.retain(|(key, _)| key != "tpl.yMd");
    let loc = Locale::from_raw(&raw).0;
    let one_day = |loc: &Locale| date_range(a, a, DateForm::Numeric, loc).as_str().to_owned();
    assert_eq!([one_day(&en), one_day(&loc)], ["3/2/2026", "3/2/26"]);
}

/// Two different days whose texts read the same in a form that shows days
/// are never written as one, nor as the same text twice: a century apart in
/// two-digit years takes the medium date's text, and an era apart in a
/// locale that writes none takes ISO 8601's.
#[test]
fn a_range_whose_days_read_alike_takes_a_form_that_tells_them_apart() {
    let en = locale("en_US");
    let (now, then) = (day(2026, 3, 2), day(1926, 3, 2));
    let midnight = |d: CivilDate| CivilDateTime::new(d, 0, 0, 0, 0).unwrap();
    let text = |d: CivilDate, form, loc: &Locale| date(midnight(d), form, loc).as_str().to_owned();
    let numeric = DateForm::Numeric;
    assert_eq!(text(now, numeric, &en), text(then, numeric, &en), "alike");
    assert_eq!(
        date_range(now, then, numeric, &en).as_str(),
        "Mar 2, 2026 \u{2013} Mar 2, 1926"
    );
    let ascii = Locale::ascii();
    let (bc, ad) = (day(-43, 3, 15), day(44, 3, 15));
    for form in [DateForm::Medium, DateForm::Year] {
        assert_eq!(text(bc, form, &ascii), text(ad, form, &ascii), "alike");
        assert_eq!(
            date_range(bc, ad, form, &ascii).as_str(),
            "-0043-03-15 \u{2013} 0044-03-15",
            "{form:?}"
        );
    }
}

/// The forms no skeleton covers: a range inside the one month or year its
/// form shows is written once, whichever end comes first; a
/// weekday form writes two weekdays within a week, and Full's dates over a
/// week or more, which its weekdays alone cannot tell apart; and a range
/// is of days, so the time forms and `DateForm::DateTime` write their
/// dates as `DateForm::Medium` does (its recovered skeleton too).
#[test]
fn range_forms_without_a_skeleton() {
    let midnight = |d: CivilDate| CivilDateTime::new(d, 0, 0, 0, 0).unwrap();
    let en = locale("en_US");
    let (mar2, mar6, mar8, mar9, apr9_2027) = (
        day(2026, 3, 2),
        day(2026, 3, 6),
        day(2026, 3, 8),
        day(2026, 3, 9),
        day(2027, 4, 9),
    );
    let ym = DateForm::YearMonth;
    assert_eq!(date_range(mar2, mar9, ym, &en).as_str(), "Mar 2026");
    assert_eq!(date_range(mar9, mar2, ym, &en).as_str(), "Mar 2026");
    assert_eq!(
        date_range(mar2, day(2026, 4, 9), ym, &en).as_str(),
        "Mar \u{2013} Apr 2026"
    );
    assert_eq!(
        date_range(mar2, apr9_2027, ym, &en).as_str(),
        "Mar 2026 \u{2013} Apr 2027"
    );
    assert_eq!(
        date_range(day(2026, 4, 9), mar2, ym, &en).as_str(),
        "Apr 2026 \u{2013} Mar 2026"
    );
    // Weekdays: within a week, and over one.
    assert_eq!(
        date_range(mar2, mar6, DateForm::WeekdayShort, &en).as_str(),
        "Mon \u{2013} Fri"
    );
    assert_eq!(
        date_range(mar2, mar8, DateForm::WeekdayLong, &en).as_str(),
        "Monday \u{2013} Sunday"
    );
    assert_eq!(
        date_range(mar2, mar2, DateForm::WeekdayShort, &en).as_str(),
        "Mon"
    );
    for form in [DateForm::WeekdayShort, DateForm::WeekdayLong] {
        for (x, y) in [(mar2, mar9), (mar9, mar2), (mar2, apr9_2027)] {
            assert_eq!(
                date_range(x, y, form, &en).as_str(),
                date_range(x, y, DateForm::Full, &en).as_str(),
                "{form:?} {x:?}..{y:?}"
            );
        }
    }
    assert_eq!(
        date_range(mar2, mar9, DateForm::WeekdayShort, &en).as_str(),
        "Monday, March 2 \u{2013} Monday, March 9, 2026"
    );
    // Time forms: Medium's dates, the recovered skeleton included.
    let (ascii, ja) = (Locale::ascii(), locale("ja_JP"));
    for loc in [&en, &ja, &ascii] {
        for form in [DateForm::Time, DateForm::TimeSeconds, DateForm::DateTime] {
            for (x, y) in [(mar2, mar9), (mar2, mar2), (mar9, mar2), (mar2, apr9_2027)] {
                assert_eq!(
                    date_range(x, y, form, loc).as_str(),
                    date_range(x, y, DateForm::Medium, loc).as_str(),
                    "{} {form:?} {x:?}..{y:?}",
                    loc.id()
                );
            }
        }
    }
    assert_eq!(
        date_range(mar2, mar9, DateForm::Time, &en).as_str(),
        "Mar 2\u{2009}\u{2013}\u{2009}9, 2026"
    );
    assert_eq!(
        date_range(mar2, mar2, DateForm::Time, &en).as_str(),
        date(midnight(mar2), DateForm::Medium, &en).as_str()
    );
    // A month and year, or a year, whose pattern fell back writes the
    // medium date, so a range inside one month still writes both its days.
    for (form, key) in [(ym, "tpl.yMMM"), (DateForm::Year, "tpl.y")] {
        let refused = with_pattern(fixture("en_US").raw, key, "QQQQ");
        let (loc, taken) = Locale::from_raw(&refused);
        assert_eq!(taken, Fallbacks::date(form));
        assert_eq!(
            date_range(mar2, mar9, form, &loc).as_str(),
            "Mar 2 \u{2013} Mar 9, 2026",
            "{form:?}"
        );
    }
    // Every fixture: a range inside one month or one year is that month or
    // year, as `date` writes it, and no form's two ends read the same.
    for id in FIXTURE_IDS {
        let loc = locale(id);
        for (form, x, y) in [
            (ym, mar2, mar9),
            (ym, mar9, mar2),
            (DateForm::Year, mar2, day(2026, 4, 9)),
        ] {
            assert_eq!(
                date_range(x, y, form, &loc).as_str(),
                date(midnight(x), form, &loc).as_str(),
                "{id} {form:?} {x:?}..{y:?}"
            );
        }
        for form in DateForm::ALL {
            for (x, y) in [(mar2, mar9), (mar2, day(2026, 3, 3)), (mar2, apr9_2027)] {
                let text = date_range(x, y, form, &loc);
                if let Some((start, end)) = text.as_str().split_once(" \u{2013} ") {
                    assert_ne!(start, end, "{id} {form:?} {x:?}..{y:?}: {text:?}");
                }
            }
        }
    }
}

/// Non-interval range forms: same-year `DateForm::Long` year stripping
/// across trailing, leading, suffix, and era-bearing scripts, `DateForm::Year`,
/// and cross-year `MonthDay`.
#[test]
fn range_long_year_and_month_day() {
    let (forced, _) = Locale::from_raw_with(&fixture("en_US").raw, Fallbacks::RANGES);

    // Same-year `DateForm::Long` fallback strips the year cleanly across
    // trailing, leading, suffix, and era-bearing scripts.
    let mar2 = day(2026, 3, 2);
    let jun14 = day(2026, 6, 14);
    assert_eq!(
        date_range(mar2, jun14, DateForm::Long, &locale("en_US")).as_str(),
        "March 2 \u{2013} June 14, 2026"
    );
    assert_eq!(
        date_range(mar2, jun14, DateForm::Long, &locale("ja_JP")).as_str(),
        "3月2日 \u{2013} 2026年6月14日"
    );
    assert_eq!(
        date_range(mar2, jun14, DateForm::Long, &locale("ko_KR")).as_str(),
        "3월 2일 \u{2013} 2026년 6월 14일"
    );
    assert_eq!(
        date_range(mar2, jun14, DateForm::Long, &locale("ru_RU")).as_str(),
        "2 марта \u{2013} 14 июня 2026\u{202f}г."
    );
    assert_eq!(
        date_range(mar2, jun14, DateForm::Long, &locale("es_ES")).as_str(),
        "2 de marzo \u{2013} 14 de junio de 2026"
    );
    let th = date_range(mar2, jun14, DateForm::Long, &locale("th_TH"));
    assert!(
        th.as_str().starts_with("2 มีนาคม \u{2013} "),
        "th_TH long same-year should drop era with year: {th:?}"
    );
    // Cross-year `DateForm::Long` keeps both years.
    assert_eq!(
        date_range(
            day(2025, 12, 28),
            day(2026, 1, 4),
            DateForm::Long,
            &locale("en_US")
        )
        .as_str(),
        "December 28, 2025 \u{2013} January 4, 2026"
    );

    // `DateForm::Year`: single-field form keeps the year on same-year and
    // joins both on cross-year.
    let en = locale("en_US");
    assert_eq!(
        date_range(day(2026, 1, 1), day(2026, 12, 31), DateForm::Year, &en).as_str(),
        "2026"
    );
    assert_eq!(
        date_range(day(2025, 1, 1), day(2026, 12, 31), DateForm::Year, &en).as_str(),
        "2025 \u{2013} 2026"
    );

    // Cross-year `MonthDay` preserves both years (recovered OS pattern uses
    // thin spaces; fallback promotes `MonthDay` to `Medium`).
    assert_eq!(
        date_range(day(2025, 12, 28), day(2026, 1, 4), DateForm::MonthDay, &en).as_str(),
        "Dec 28, 2025\u{2009}\u{2013}\u{2009}Jan 4, 2026"
    );
    assert_eq!(
        date_range(
            day(2025, 12, 28),
            day(2026, 1, 4),
            DateForm::MonthDay,
            &forced
        )
        .as_str(),
        "Dec 28, 2025 \u{2013} Jan 4, 2026"
    );
}

/// Range edge cases: reversed endpoints (`a > b`) preserve caller order
/// without eliding, BC and 5-digit years match `date()` without negative
/// `% 100`, 128-byte overflow chains `form -> Medium -> ISO`, and
/// `Locale::ascii()` / `Locale::builder()` take no fallback.
#[test]
fn range_edge_cases() {
    let en = locale("en_US");
    let (forced, _) = Locale::from_raw_with(&fixture("en_US").raw, Fallbacks::RANGES);

    // Reversed dates (`a > b`) preserve caller order without eliding, and
    // cross-year `MonthDay` promotes to `Medium`.
    assert_eq!(
        date_range(day(2026, 3, 15), day(2026, 3, 10), DateForm::Medium, &en).as_str(),
        "Mar 15, 2026 \u{2013} Mar 10, 2026"
    );
    assert_eq!(
        date_range(day(2026, 1, 4), day(2025, 12, 28), DateForm::MonthDay, &en).as_str(),
        "Jan 4, 2026 \u{2013} Dec 28, 2025"
    );
    assert_eq!(
        date_range(day(2026, 3, 15), day(2026, 3, 10), DateForm::MonthDay, &en).as_str(),
        "Mar 15 \u{2013} Mar 10"
    );

    // Non-positive (BC) and 5-digit years degrade cleanly without negative
    // `% 100` or truncation; 128-byte overflow degrades `form -> Medium -> ISO`.
    let bc_a = day(-43, 3, 15);
    let bc_b = day(-43, 3, 20);
    assert_eq!(
        date_range(bc_a, bc_b, DateForm::Medium, &en).as_str(),
        "Mar 15\u{2009}\u{2013}\u{2009}20, 44"
    );
    assert_eq!(
        date_range(bc_a, bc_b, DateForm::Medium, &forced).as_str(),
        "Mar 15 \u{2013} Mar 20, 44"
    );
    let yr0 = date_range(day(0, 1, 1), day(0, 1, 5), DateForm::Numeric, &en);
    assert!(
        !yr0.as_str().contains('-'),
        "no negative two-digit year: {yr0:?}"
    );
    let five_digit = date_range(day(12_026, 3, 1), day(12_026, 3, 15), DateForm::Medium, &en);
    assert_eq!(
        five_digit.as_str(),
        "Mar 1\u{2009}\u{2013}\u{2009}15, 12026"
    );
    let big_cross = date_range(
        day(12_025, 12, 28),
        day(12_026, 1, 4),
        DateForm::Medium,
        &en,
    );
    assert_eq!(
        big_cross.as_str(),
        "Dec 28, 12025\u{2009}\u{2013}\u{2009}Jan 4, 12026"
    );

    // 128-byte overflow chain: an artificially wide Long pattern degrades
    // to Medium, and when Medium also overflows, degrades to ISO 8601.
    let pad = "'".to_owned() + &"x".repeat(55) + "'";
    let wide_long = with_pattern(
        fixture("en_US").raw,
        "date.long",
        &format!("{pad} MMMM d, y"),
    );
    let (wide_loc, _) = Locale::from_raw(&wide_long);
    let degraded_to_med = date_range(
        day(2025, 12, 28),
        day(2026, 1, 4),
        DateForm::Long,
        &wide_loc,
    );
    assert_eq!(
        degraded_to_med.as_str(),
        "Dec 28, 2025 \u{2013} Jan 4, 2026"
    );
    let wide_both = with_pattern(wide_long, "date.medium", &format!("{pad} MMM d, y"));
    let (wide_both_loc, _) = Locale::from_raw_with(&wide_both, Fallbacks::RANGES);
    let degraded_to_iso = date_range(
        day(2025, 12, 28),
        day(2026, 1, 4),
        DateForm::Long,
        &wide_both_loc,
    );
    assert_eq!(degraded_to_iso.as_str(), "2025-12-28 \u{2013} 2026-01-04");

    // `Locale::ascii()` and `Locale::builder().build()` have no range samples
    // and use the en-dash fallback with `Fallbacks::NONE`.
    let ascii = Locale::ascii();
    assert_eq!(
        date_range(day(2026, 3, 1), day(2026, 3, 15), DateForm::Medium, &ascii).as_str(),
        "1 Mar \u{2013} 15 Mar 2026"
    );
    assert_eq!(
        date_range(
            day(2025, 12, 28),
            day(2026, 1, 4),
            DateForm::Numeric,
            &ascii
        )
        .as_str(),
        "2025-12-28 \u{2013} 2026-01-04"
    );
    let (built, taken) = Locale::builder().build();
    assert_eq!(taken, Fallbacks::NONE);
    assert_eq!(
        date_range(day(2026, 3, 1), day(2026, 3, 15), DateForm::Medium, &built).as_str(),
        "1 Mar \u{2013} 15 Mar 2026"
    );
}

/// Word-boundary guard: a short month name (`Mar`) must not match mid-word
/// inside a wide month name (`March`), so wide-month samples select `Wide`.
#[test]
fn range_month_word_boundary() {
    let mut wide_en = fixture("en_US").raw;
    wide_en.ranges[0].1 = vec![
        "March 2\u{2009}\u{2013}\u{2009}9, 2026".to_owned(),
        "May 4\u{2009}\u{2013}\u{2009}July 8, 2026".to_owned(),
        "July 3, 2025\u{2009}\u{2013}\u{2009}February 8, 2026".to_owned(),
    ];
    let (wide_en_loc, taken) = Locale::from_raw(&wide_en);
    assert_eq!(taken, Fallbacks::NONE);
    assert_eq!(
        date_range(
            day(2026, 1, 15),
            day(2026, 1, 20),
            DateForm::Medium,
            &wide_en_loc
        )
        .as_str(),
        "January 15\u{2009}\u{2013}\u{2009}20, 2026"
    );

    // Attached leading prefix (as in Hebrew `במרץ`) still recovers cleanly.
    let mut prefixed = fixture("en_US").raw;
    prefixed.ranges[0].1 = vec![
        "2\u{2013}9 inMar 2026".to_owned(),
        "4 inMay \u{2013} 8 inJul 2026".to_owned(),
        "3 inJul 2025 \u{2013} 8 inFeb 2026".to_owned(),
    ];
    let (prefixed_loc, taken) = Locale::from_raw(&prefixed);
    assert_eq!(taken, Fallbacks::NONE);
    assert_eq!(
        date_range(
            day(2026, 1, 15),
            day(2026, 1, 20),
            DateForm::Medium,
            &prefixed_loc
        )
        .as_str(),
        "15\u{2013}20 inJan 2026"
    );
}
