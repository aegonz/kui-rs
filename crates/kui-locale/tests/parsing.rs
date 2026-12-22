//! Numbers read back (design note §3.8 and §9, tests 1-5): the German case
//! exactly, every fixture's own output read back to the value, every prefix
//! of it while typing, the marks' roles typed and pasted, and the limits.

use kui_locale::testing::{FIXTURE_IDS, fixture};
use kui_locale::{
    Currency, FieldKind, Fixed, Fmt, Locale, Marks, NumberParse, NumberStyle, ParseError, Parsed,
    Partial, UTF8_MAX, check_partial, detect_marks, is_number_key, parse_number,
};

const EUR: Currency = Currency::code(*b"EUR");
const USD: Currency = Currency::code(*b"USD");

fn locale(id: &str) -> Locale {
    Locale::from_raw(&fixture(id).raw).0
}

fn money(raw: i64, scale: u8, currency: Currency) -> Parsed {
    Parsed {
        value: Fixed::new(raw, scale),
        currency: Some(currency),
        percent: false,
    }
}

/// Test 1: `1.234,56 €` under de_DE and en_DE, with U+0020, U+00A0 or no
/// space before the symbol, and negative.
#[test]
fn german_money_parses_exactly() {
    for id in ["de_DE", "en_DE"] {
        let loc = locale(id);
        let typed = NumberParse::typed().money(EUR);
        for text in ["1.234,56 €", "1.234,56\u{a0}€", "1.234,56€", "€ 1.234,56"] {
            assert_eq!(
                parse_number(text, &loc, typed),
                Ok(money(123_456, 2, EUR)),
                "{id}: {text:?}"
            );
            // A plain number field takes the locale's currency too.
            assert_eq!(
                parse_number(text, &loc, NumberParse::typed()),
                Ok(money(123_456, 2, EUR)),
                "{id}: {text:?} as a number"
            );
        }
        assert_eq!(
            parse_number("-1.234,56 €", &loc, typed),
            Ok(money(-123_456, 2, EUR))
        );
        assert_eq!(
            parse_number("1.234,56", &loc, typed),
            Ok(Parsed {
                value: Fixed::new(123_456, 2),
                currency: None,
                percent: false,
            }),
            "no symbol written"
        );
        assert_eq!(
            parse_number("1.23,4 €", &loc, typed),
            Err(ParseError::Grouping { at: 4 })
        );
        assert_eq!(
            parse_number("1,234.56 €", &loc, typed),
            Err(ParseError::Grouping { at: 5 }),
            "English marks typed under German facts"
        );
        assert_eq!(
            parse_number("1,234.56 €", &loc, NumberParse::pasted().money(EUR)),
            Ok(money(123_456, 2, EUR)),
            "pasted: the last mark is the decimal mark"
        );
        assert_eq!(
            parse_number("1.234,56 $", &loc, typed),
            Err(ParseError::WrongCurrency { at: 9 })
        );
        assert_eq!(
            parse_number("1.234,56 USD", &loc, typed),
            Err(ParseError::WrongCurrency { at: 9 })
        );
    }
}

/// Every number style's output in `loc` for `value`, with the parse that
/// reads it back and the value it must give.
fn styles(value: Fixed, loc: &Locale, i: usize) -> [(Fmt, NumberParse, Fixed); 4] {
    let code = loc.currency();
    let digits = loc.currency_digits(code).min(4);
    let amount = Fixed::new(value.raw, digits);
    let ratio = Fixed::new(value.raw, 2 + (i % 3) as u8);
    let typed = NumberParse::typed();
    [
        (Fmt::number(value), typed, value),
        (Fmt::money(amount, code), typed.money(code), amount),
        (
            Fmt::money(amount, code).accounting(),
            typed.money(code),
            amount,
        ),
        (Fmt::percent(ratio), typed, ratio),
    ]
}

/// Test 2, the parse half: every fixture's own output for each number
/// style reads back to the value it was made from, at the scale shown,
/// ar_EG's digits, marks and bidi marks included: 100,000 values per
/// fixture and style, 1 to 19 digits within `i64`, both signs, scales 0 to
/// 4 (a percentage's ratio at 2 to 4, so its hundreds stay within `i64`).
#[test]
fn format_parse_round_trip() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let (mut read, mut long) = (0, 0);
    let mut out = [0_u8; UTF8_MAX];
    for id in FIXTURE_IDS {
        let loc = locale(id);
        for i in 0..100_000_usize {
            let digits = 1 + (next() % 19) as u32;
            let low = 10_u64.pow(digits - 1);
            let magnitude = (low + next() % (9 * low)).min(i64::MAX as u64) as i64;
            let raw = if next() & 1 == 0 {
                magnitude
            } else {
                -magnitude
            };
            let value = Fixed::new(raw, (next() % 5) as u8);
            long += usize::from(digits >= 16);
            for (fmt, opts, want) in styles(value, &loc, i) {
                let text = fmt.figure(&loc).write_utf8(&mut out);
                match parse_number(text, &loc, opts) {
                    Ok(parsed) if parsed.value == want => read += 1,
                    // Built only when a check fails.
                    other => panic!("{id}: {text:?} ({fmt:?}) read {other:?}, want {want:?}"),
                }
            }
        }
    }
    assert_eq!(read, FIXTURE_IDS.len() * 100_000 * 4);
    assert!(
        long > FIXTURE_IDS.len() * 10_000,
        "{long} values of 16 to 19 digits"
    );
}

/// Test 3: every prefix of every fixture's output for each style (the
/// OS's own goldens included) is a number or may become one.
#[test]
fn typing_prefixes_never_invalid() {
    let mut checked = 0;
    for id in FIXTURE_IDS {
        let fx = fixture(id);
        let loc = locale(id);
        let mut texts: Vec<(String, NumberParse)> = fx
            .goldens
            .iter()
            .filter(|(key, _)| {
                ["decimal.", "percent.", "currency.", "accounting."]
                    .iter()
                    .any(|p| key.starts_with(p))
            })
            .map(|(key, text)| {
                // Money's keys name their currency: `currency.CHF.1`.
                let currency = key.split('.').nth(1).and_then(Currency::parse);
                let opts = match currency {
                    Some(c) if key.split('.').count() == 3 => NumberParse::typed().money(c),
                    _ => NumberParse::typed(),
                };
                (text.clone(), opts)
            })
            .collect();
        for (i, raw) in [123_456_789_i64, -98_765, 5, -1_234_567_891_234]
            .iter()
            .enumerate()
        {
            for (fmt, opts, _) in styles(Fixed::new(*raw, 2), &loc, i) {
                texts.push((fmt.figure(&loc).to_string(), opts));
            }
        }
        assert!(texts.len() > 20, "{id}: the goldens hold the styles");
        for (text, opts) in &texts {
            for (end, _) in text.char_indices().skip(1).chain([(text.len(), ' ')]) {
                let prefix = &text[..end];
                let partial = check_partial(prefix, &loc, *opts);
                assert!(
                    !matches!(partial, Partial::Invalid { .. }),
                    "{id}: {prefix:?} of {text:?} is {partial:?}"
                );
                checked += 1;
            }
            assert!(
                matches!(check_partial(text, &loc, *opts), Partial::Valid(_)),
                "{id}: {text:?} whole"
            );
        }
    }
    assert!(checked > 10_000, "{checked} prefixes");
}

/// The prefixes the design names, and what typing past a number makes.
#[test]
fn partial_entries() {
    let de = locale("de_DE");
    let en = locale("en_US");
    let money = NumberParse::typed().money(EUR);
    for text in ["", "-", "(", "€ ", "1.", "1.234,", "1.2", "1 E", "1 EU"] {
        assert_eq!(
            check_partial(text, &de, money),
            Partial::Incomplete,
            "{text:?}"
        );
    }
    assert_eq!(
        check_partial("($1,234", &en, NumberParse::typed()),
        Partial::Incomplete
    );
    // A decimal mark typed first starts the number (`.` before `.5`), and
    // a mark may follow a bidi mark after the digits.
    let typed = NumberParse::typed();
    for (text, opts) in [
        (".", typed),
        ("-.", typed),
        ("(.", typed),
        ("$.", typed.money(USD)),
        ("1\u{200e}.", typed),
    ] {
        assert_eq!(
            check_partial(text, &en, opts),
            Partial::Incomplete,
            "{text:?}"
        );
    }
    assert!(matches!(
        check_partial("1\u{200e}.5", &en, typed),
        Partial::Valid(_)
    ));
    assert_eq!(check_partial(",", &de, typed), Partial::Incomplete);
    // A grouping mark cannot start one.
    assert_eq!(check_partial(".", &de, typed), Partial::Invalid { at: 0 });
    assert_eq!(check_partial(" ", &de, typed), Partial::Incomplete);
    for id in FIXTURE_IDS {
        let loc = locale(id);
        let mark = loc.decimal();
        let half = format!("{mark}5");
        if matches!(check_partial(&half, &loc, typed), Partial::Valid(_)) {
            assert_eq!(
                check_partial(&half[..mark.len_utf8()], &loc, typed),
                Partial::Incomplete,
                "{id}: {mark:?}"
            );
        }
    }
    assert!(matches!(
        check_partial("1.234,5", &de, money),
        Partial::Valid(_)
    ));
    for (text, at) in [
        ("1,2,", 3),
        ("1.2345", 6),
        ("x", 0),
        ("1,2,3", 3),
        ("1€€", 4),
    ] {
        assert_eq!(
            check_partial(text, &de, money),
            Partial::Invalid { at },
            "{text:?}"
        );
    }
}

/// No grouping starts with a zero, so a mark after one never groups, and
/// `0.125` is never 125. Typed where the mark groups, the text is refused
/// at the mark, as soon as it is typed; pasted, a single `.` or `,` there
/// is the decimal mark, as it is after more than three digits.
#[test]
fn a_mark_after_a_leading_zero_never_groups() {
    let (de, en) = (locale("de_DE"), locale("en_US"));
    let (typed, pasted) = (NumberParse::typed(), NumberParse::pasted());
    let value = |text: &str, loc: &Locale, opts: NumberParse| {
        parse_number(text, loc, opts).map(|p| p.value)
    };
    let read = |raw, scale| Ok(Fixed::new(raw, scale));
    let refused = |at| Err(ParseError::Grouping { at });
    for (text, loc, as_typed, as_pasted) in [
        ("0.125", &de, refused(1), read(125, 3)),
        ("0.125", &en, read(125, 3), read(125, 3)),
        ("-0,125", &de, read(-125, 3), read(-125, 3)),
        ("-0,125", &en, refused(2), read(-125, 3)),
        ("0,500", &de, read(500, 3), read(500, 3)),
        ("0,500", &en, refused(1), read(500, 3)),
        ("1234.56", &de, refused(4), read(123_456, 2)),
        ("1234.56", &en, read(123_456, 2), read(123_456, 2)),
        ("1234,567", &en, refused(4), read(1_234_567, 3)),
        ("\u{ff10}.125", &de, refused(3), read(125, 3)),
        ("012.345", &de, refused(3), read(12_345, 3)),
        ("0.000", &de, refused(1), read(0, 3)),
        // A second mark leaves the zero's group a group, which is wrong
        // however it is read.
        ("0.125,5", &de, refused(1), refused(1)),
        ("0.125.000", &de, refused(1), refused(1)),
    ] {
        assert_eq!(value(text, loc, typed), as_typed, "{text:?} typed");
        assert_eq!(value(text, loc, pasted), as_pasted, "{text:?} pasted");
        // A column of one such value decides its marks the same way.
        if let Some(marks) = detect_marks(&[text]) {
            assert_eq!(
                value(text, loc, pasted.marks(marks)),
                as_pasted,
                "{text:?}: {marks:?}"
            );
        }
    }
    // An amount and a percentage too, and marks the caller gives.
    assert_eq!(value("0.125 €", &de, typed.money(EUR)), refused(1));
    assert_eq!(value("0.125 €", &de, pasted.money(EUR)), read(125, 3));
    assert_eq!(value("0.125 %", &de, pasted), read(125, 5));
    let given = pasted.marks(Marks {
        decimal: ',',
        grouping: Some('.'),
    });
    assert_eq!(value("0.125", &de, given), refused(1));
    // While typing, the field is wrong at the mark and not three digits on.
    for text in ["0.", "0.1", "0.12", "0.125"] {
        assert_eq!(
            check_partial(text, &de, typed),
            Partial::Invalid { at: 1 },
            "{text:?}"
        );
    }
    assert!(matches!(check_partial("0", &de, typed), Partial::Valid(_)));
    assert_eq!(check_partial("0,", &de, typed), Partial::Incomplete);
    assert!(matches!(
        check_partial("0,1", &de, typed),
        Partial::Valid(_)
    ));
}

/// A pasted lone mark that no grouping writes is the decimal mark in every
/// region. One that could group takes the region's own role, in its numbers
/// or its money, and where that is no answer the text is refused: it can
/// mean two amounts.
#[test]
fn a_pasted_number_with_a_mark_of_no_known_role_is_refused() {
    let pasted = NumberParse::pasted();
    let value = |text: &str, loc: &Locale, opts: NumberParse| {
        parse_number(text, loc, opts).map(|p| p.value)
    };
    let read = |raw, scale| Ok(Fixed::new(raw, scale));
    let refused = Err(ParseError::Grouping { at: 1 });
    for (id, text, want) in [
        // Not before exactly three digits: no grouping, whatever the region
        // groups with.
        ("de_DE", "12.50", read(1250, 2)),
        ("en_US", "12,50", read(1250, 2)),
        ("en_IN", "12,50", read(1250, 2)),
        ("de_DE", "1.2345", read(12_345, 4)),
        ("de_DE", ".5", read(5, 1)),
        ("ar_EG", "12.50", read(1250, 2)),
        // The region's own role, for its decimal mark too.
        ("de_DE", "1.234", read(1234, 0)),
        ("de_DE", "1,234", read(1234, 3)),
        ("en_US", "1,234", read(1234, 0)),
        ("en_US", "1.234", read(1234, 3)),
        ("de_CH", "1.234", read(1234, 3)),
        // Austria groups its numbers with a space and its money with `.`.
        ("de_AT", "1.234", read(1234, 0)),
        // No role there: 1234 or 1.234. Under Arabic marks the locale does
        // not say how its region writes the Latin ones.
        ("ar_EG", "1,234", refused),
        ("ar_EG", "1.234", refused),
        ("de_CH", "1,234", refused),
        ("fr_FR", "1.234", refused),
        ("sv_SE", "1.234", refused),
    ] {
        let loc = locale(id);
        assert_eq!(value(text, &loc, pasted), want, "{id} {text:?}");
        // As money the same, but for a decimal mark before three digits:
        // the currencies here have two decimals. A field of three has it.
        let own = pasted.money(loc.currency());
        let three = want == read(1234, 3);
        let as_money = if three { refused } else { want };
        assert_eq!(value(text, &loc, own), as_money, "{id} {text:?} as money");
        let fine = value(text, &loc, own.decimals(3));
        assert_eq!(fine, want, "{id} {text:?} as money of three decimals");
        let coarse = value(text, &loc, pasted.decimals(2));
        assert_eq!(coarse, as_money, "{id} {text:?} of two decimals");
    }
    // With its sign, in the region's currency or another asked for, and in
    // a currency of three decimals.
    let de = locale("de_DE");
    let kwd = Currency::code(*b"KWD");
    for (text, currency, want) in [
        ("1,234 €", EUR, refused),
        ("$1,234", USD, Err(ParseError::Grouping { at: 2 })),
        ("1.234 €", EUR, read(1234, 0)),
        ("1,23 €", EUR, read(123, 2)),
        ("0,125 €", EUR, read(125, 3)),
        ("1.234,567 €", EUR, read(1_234_567, 3)),
        ("KWD 1,234", kwd, read(1234, 3)),
    ] {
        let opts = pasted.money(currency);
        assert_eq!(value(text, &de, opts), want, "{text:?}");
    }
    // A plain field too, when the text names a currency.
    assert_eq!(value("1,234 €", &de, pasted), refused);
    // Numbers and money that give one mark opposite roles: no answer.
    let (torn, _) = Locale::builder()
        .marks('.', ',')
        .money_marks(',', '.')
        .build();
    for text in ["1.234", "1,234"] {
        for opts in [pasted, pasted.money(EUR), pasted.money(EUR).decimals(3)] {
            assert_eq!(value(text, &torn, opts), refused, "{text:?} {opts:?}");
        }
    }
    assert_eq!(value("1,234.5", &torn, pasted), read(12_345, 1));
    assert_eq!(value("12,50", &torn, pasted), read(1250, 2));
    // Another mark or more digits tell the role: no end of the typing.
    assert_eq!(
        check_partial("1.234", &locale("fr_FR"), pasted),
        Partial::Incomplete
    );
    assert!(matches!(
        check_partial("1.234 €", &locale("fr_FR"), pasted.money(EUR)),
        Partial::Invalid { .. }
    ));
    // Groups are the region's own sizes, beside threes.
    let (fours, _) = Locale::builder()
        .grouping(NumberStyle::Decimal, 4, 0)
        .build();
    let written = Fmt::number(Fixed::new(12_345, 0))
        .figure(&fours)
        .to_string();
    assert_eq!(written, "1,2345");
    assert_eq!(value(&written, &fours, pasted), read(12_345, 0));
    assert_eq!(value("1,234", &fours, pasted), read(1234, 0));
    assert_eq!(value("12,50", &fours, pasted), read(1250, 2));
    // In every region: a leading zero is never a group, typed or pasted,
    // and what the region writes for a value is read back as it.
    for id in FIXTURE_IDS {
        let loc = locale(id);
        let own = loc.grouping();
        if !matches!(own, '.' | ',' | '\0') {
            let text = format!("0{own}125");
            for opts in [pasted, NumberParse::typed()] {
                assert_eq!(value(&text, &loc, opts), refused, "{id} {text:?} {opts:?}");
            }
        }
        for text in ["0.125", "0,125"] {
            assert_eq!(value(text, &loc, pasted), read(125, 3), "{id} {text:?}");
            let typed = value(text, &loc, NumberParse::typed());
            assert!(
                typed == read(125, 3) || typed.is_err(),
                "{id} {text:?} typed: {typed:?}"
            );
        }
        for (raw, scale) in [
            (125, 3),
            (1250, 2),
            (1234, 0),
            (1234, 3),
            (123_450, 2),
            (-1_234_567, 3),
            (1_234_567_890, 2),
        ] {
            let written = Fmt::number(Fixed::new(raw, scale)).figure(&loc).to_string();
            assert_eq!(
                value(&written, &loc, pasted),
                read(raw, scale),
                "{id} {written:?}"
            );
        }
    }
}

/// Test 4: the marks' roles, typed and pasted, money's own marks, given
/// marks, a column's marks, and a percentage as its ratio.
#[test]
fn marks_and_ambiguity() {
    let de = locale("de_DE");
    let en = locale("en_US");
    let typed = NumberParse::typed();
    let pasted = NumberParse::pasted();
    let value = |text: &str, loc: &Locale, opts: NumberParse| {
        parse_number(text, loc, opts).map(|p| p.value)
    };
    // A single ambiguous mark takes the locale's role.
    assert_eq!(value("1.234", &de, typed), Ok(Fixed::new(1234, 0)));
    assert_eq!(value("1.234", &en, typed), Ok(Fixed::new(1234, 3)));
    assert_eq!(value("1.234", &de, pasted), Ok(Fixed::new(1234, 0)));
    assert_eq!(value("1.234", &en, pasted), Ok(Fixed::new(1234, 3)));
    // Typed under German facts, English marks are wrong; pasted, read.
    assert!(matches!(
        value("1,234.56", &de, typed),
        Err(ParseError::Grouping { .. })
    ));
    assert_eq!(value("1,234.56", &de, pasted), Ok(Fixed::new(123_456, 2)));
    // Pasted, the last of two marks is the decimal mark only when it may
    // be one: a space or an apostrophe last is no number.
    for text in ["1,234 567", "1.234'567", "1.234 567"] {
        for loc in [&en, &de] {
            assert!(
                matches!(value(text, loc, pasted), Err(ParseError::Grouping { .. })),
                "{text:?}"
            );
        }
    }
    // A repeated mark groups, whatever the locale says of it.
    assert_eq!(
        value("1.234.567", &en, pasted),
        Ok(Fixed::new(1_234_567, 0))
    );
    assert!(matches!(
        value("1.234.567", &en, typed),
        Err(ParseError::TwoDecimals { at: 5 })
    ));
    // Groups of three pasted under Indian grouping.
    let en_in = locale("en_IN");
    assert_eq!(
        value("1,234,567.89", &en_in, pasted),
        Ok(Fixed::new(123_456_789, 2))
    );
    assert!(value("1,234,567.89", &en_in, typed).is_err());
    assert_eq!(
        value("12,34,567.89", &en_in, typed),
        Ok(Fixed::new(123_456_789, 2))
    );
    // de_AT: money groups with `.`, numbers with U+00A0.
    let de_at = locale("de_AT");
    assert_eq!(
        value("€ 1.234,56", &de_at, typed.money(EUR)),
        Ok(Fixed::new(123_456, 2))
    );
    assert_eq!(
        value("1\u{a0}234,56", &de_at, typed),
        Ok(Fixed::new(123_456, 2))
    );
    assert_eq!(value("1 234,56", &de_at, typed), Ok(Fixed::new(123_456, 2)));
    // fr_FR groups with U+202F: a typed U+0020 does too.
    let fr = locale("fr_FR");
    assert_eq!(value("1 234,5", &fr, typed), Ok(Fixed::new(12_345, 1)));
    // fr_CH writes money with a `.` decimal mark.
    let fr_ch = locale("fr_CH");
    let chf = Currency::code(*b"CHF");
    assert_eq!(
        value("CHF 1'234.50", &fr_ch, typed.money(chf)),
        Ok(Fixed::new(123_450, 2))
    );
    // Given marks: a bank's CSV under German facts.
    let csv = pasted.marks(Marks {
        decimal: '.',
        grouping: None,
    });
    assert_eq!(value("1234.56", &de, csv), Ok(Fixed::new(123_456, 2)));
    assert!(value("1.234,56", &de, csv).is_err());
    assert_eq!(
        detect_marks(&["1234.56", "12.5", "7"]),
        Some(Marks {
            decimal: '.',
            grouping: None
        })
    );
    // A percentage is its ratio.
    assert_eq!(
        parse_number("12,5 %", &de, typed),
        Ok(Parsed {
            value: Fixed::new(125, 3),
            currency: None,
            percent: true,
        })
    );
    assert_eq!(value("%12.5", &en, typed), Ok(Fixed::new(125, 3)));
    // Signs: after the number, in parentheses, fullwidth digits, U+2212.
    assert_eq!(value("1.234,56-", &de, typed), Ok(Fixed::new(-123_456, 2)));
    assert_eq!(
        value("($1,234.00)", &en, typed.money(USD)),
        Ok(Fixed::new(-123_400, 2))
    );
    assert_eq!(value("１２３", &en, typed), Ok(Fixed::new(123, 0)));
    assert_eq!(value("\u{2212}5", &en, typed), Ok(Fixed::new(-5, 0)));
    assert_eq!(value("+5", &en, typed), Ok(Fixed::new(5, 0)));
    assert_eq!(value(".5", &en, typed), Ok(Fixed::new(5, 1)));
    assert_eq!(value("", &en, typed), Err(ParseError::Empty));
    assert_eq!(
        value("--5", &en, typed),
        Err(ParseError::Character { at: 1 })
    );
    assert_eq!(
        value("5a", &en, typed),
        Err(ParseError::Character { at: 1 })
    );
}

/// A currency's symbol that begins its own code (fr_FR's FRF is `F`): the
/// code is read whole, the symbol alone too, and the code typed in part
/// may become either.
#[test]
fn a_symbol_that_begins_its_code() {
    let fr = locale("fr_FR");
    let frf = Currency::code(*b"FRF");
    let money = NumberParse::typed().money(frf);
    for text in ["F 100", "FRF 100", "100 FRF", "100\u{a0}F", "100 frf"] {
        assert_eq!(
            parse_number(text, &fr, money).map(|p| (p.value, p.currency)),
            Ok((Fixed::new(100, 0), Some(frf))),
            "{text:?}"
        );
    }
    assert_eq!(check_partial("100 FR", &fr, money), Partial::Incomplete);
    assert_eq!(check_partial("FR", &fr, money), Partial::Incomplete);
    assert!(matches!(
        check_partial("100 F", &fr, money),
        Partial::Valid(_)
    ));
}

/// Test 5, the parse half: the ends of `i64` read back; one past them is
/// `Overflow`; 19 decimals are too many.
#[test]
fn limits() {
    let en = locale("en_US");
    let typed = NumberParse::typed();
    let value = |text: &str| parse_number(text, &en, typed).map(|p| p.value);
    assert_eq!(
        value("9,223,372,036,854,775,807"),
        Ok(Fixed::new(i64::MAX, 0))
    );
    assert_eq!(
        value("-9,223,372,036,854,775,808"),
        Ok(Fixed::new(i64::MIN, 0))
    );
    assert_eq!(
        value("(9,223,372,036,854,775,808)"),
        Ok(Fixed::new(i64::MIN, 0))
    );
    assert_eq!(value("9223372036854775808"), Err(ParseError::Overflow));
    assert_eq!(value("-9223372036854775809"), Err(ParseError::Overflow));
    assert_eq!(
        value("0.922337203685477580"),
        Ok(Fixed::new(922_337_203_685_477_580, 18))
    );
    assert_eq!(
        value("0.1234567890123456789"),
        Err(ParseError::TooManyDecimals)
    );
    assert_eq!(
        parse_number("1.23456789012345678 %", &en, typed),
        Err(ParseError::TooManyDecimals),
        "a percentage's ratio has two more decimals"
    );
    for v in [i64::MAX, i64::MIN, 0, -1] {
        let text = Fmt::number(Fixed::new(v, 3)).figure(&en).to_string();
        assert_eq!(value(&text), Ok(Fixed::new(v, 3)), "{text}");
    }
    // A position past 65,535 bytes is 65,535.
    let long = format!("{}x", " ".repeat(70_000));
    assert_eq!(value(&long), Err(ParseError::Character { at: u16::MAX }));
}

#[test]
fn keys_a_field_takes() {
    let de = locale("de_DE");
    for key in ["1", "５", ",", ".", "-", "+", "12,5"] {
        assert!(is_number_key(key, &de, FieldKind::Number), "{key:?}");
    }
    for key in ["a", "%", "€", " ", "", "e", "٣"] {
        assert!(!is_number_key(key, &de, FieldKind::Number), "{key:?}");
    }
    for key in ["€", " ", "\u{a0}", "E", "u", "1"] {
        assert!(is_number_key(key, &de, FieldKind::Money), "{key:?}");
    }
    assert!(!is_number_key("$", &de, FieldKind::Money));
    assert!(is_number_key("%", &de, FieldKind::Percent));
    // Parentheses are a minus in every field; a percentage takes spaces
    // (`12,5 %`); a symbol's letters in either case.
    for kind in [FieldKind::Number, FieldKind::Money, FieldKind::Percent] {
        assert!(is_number_key("(", &de, kind) && is_number_key(")", &de, kind));
    }
    assert!(is_number_key(" ", &de, FieldKind::Percent));
    assert!(is_number_key("\u{a0}", &de, FieldKind::Percent));
    let pln = Currency::code(*b"PLN");
    let pl = kui_locale::LocaleBuilder::from_raw(fixture("de_DE").raw)
        .currency(pln)
        .add_currency(pln, "zł", 2, [false, false])
        .build()
        .0;
    assert!(is_number_key("Z", &pl, FieldKind::Money));
    assert!(!is_number_key("Z", &pl, FieldKind::Number));
    assert!(!is_number_key("'", &de, FieldKind::Number));
    let ar = locale("ar_EG");
    assert!(is_number_key("٣", &ar, FieldKind::Number));
    assert!(is_number_key("\u{66b}", &ar, FieldKind::Number));
}

/// A currency is matched as search matches text (§3.8, §3.9): its symbol
/// or code in any case, with or without accents, in fullwidth letters, its
/// accents written as combining marks; another currency's code or symbol
/// too.
#[test]
fn currencies_match_through_the_fold() {
    let builder = |code: &[u8; 3], symbol: &str| {
        let currency = Currency::code(*code);
        let loc = kui_locale::LocaleBuilder::from_raw(fixture("de_DE").raw)
            .currency(currency)
            .add_currency(currency, symbol, 2, [false, false])
            .build()
            .0;
        (currency, loc)
    };
    let (pln, pl) = builder(b"PLN", "zł");
    let (czk, cz) = builder(b"CZK", "Kč");
    let de = locale("de_DE");
    let cases = [
        (
            &pl,
            pln,
            [
                "12,30 zł",
                "12,30 ZŁ",
                "12,30 Zł",
                "12,30 ＰＬＮ",
                "12,30 pln",
            ],
        ),
        (
            &cz,
            czk,
            [
                "12,30 Kč",
                "12,30 KČ",
                "12,30 Kc\u{30c}",
                "12,30 kč",
                "12,30 ＣＺＫ",
            ],
        ),
        (
            &de,
            EUR,
            [
                "12,30 €",
                "12,30 eur",
                "12,30 ＥＵＲ",
                "12,30 Eur",
                "€\u{301} 12,30",
            ],
        ),
    ];
    for (loc, currency, texts) in cases {
        for text in texts {
            assert_eq!(
                parse_number(text, loc, NumberParse::typed().money(currency)),
                Ok(money(1230, 2, currency)),
                "{text:?}"
            );
        }
    }
    let typed = NumberParse::typed();
    assert_eq!(
        check_partial("12,30 Z", &pl, typed.money(pln)),
        Partial::Incomplete
    );
    assert_eq!(
        check_partial("12,30 ｚ", &pl, typed.money(pln)),
        Partial::Incomplete
    );
    assert_eq!(
        parse_number("12,30 z", &pl, typed.money(pln)),
        Err(ParseError::Character { at: 6 })
    );
    // A token never ends inside one character's fold: `s` is not `ß`.
    let (xsu, s_loc) = builder(b"XSU", "s");
    assert_eq!(
        parse_number("12 s", &s_loc, typed.money(xsu)),
        Ok(money(12, 0, xsu))
    );
    assert_eq!(
        parse_number("12 ß", &s_loc, typed.money(xsu)),
        Err(ParseError::Character { at: 3 })
    );
    // A code ends where a character's fold ends: `uß` folds to `uss`, the
    // code USS; `usß` would end it inside `ß`.
    assert_eq!(
        parse_number("1,00 uß", &de, typed.money(EUR)),
        Err(ParseError::WrongCurrency { at: 5 })
    );
    assert_eq!(
        parse_number("1,00 usß", &de, typed.money(EUR)),
        Err(ParseError::Character { at: 5 })
    );
    // Another currency, folded, is the wrong one.
    for (text, at) in [
        ("1,00 usd", 5),
        ("1,00 ＵＳＤ", 5),
        ("1,00 ＄", 5),
        ("1,00 Pln", 5),
    ] {
        assert_eq!(
            parse_number(text, &de, typed.money(EUR)),
            Err(ParseError::WrongCurrency { at }),
            "{text:?}"
        );
    }
    // The keys a money field takes: what folds into its symbol or code.
    for key in ["Ł", "ł", "Ｚ", "p", "Ｎ"] {
        assert!(is_number_key(key, &pl, FieldKind::Money), "{key:?}");
    }
    // A combining caron folds to nothing after `c`, as the parser reads it.
    for key in ["č", "Č", "ｋ", "z", "\u{30c}", "c\u{30c}"] {
        assert!(is_number_key(key, &cz, FieldKind::Money), "{key:?}");
    }
    assert!(!is_number_key("\u{30c}", &cz, FieldKind::Number));
    assert!(is_number_key("ｅ", &de, FieldKind::Money));
    assert!(!is_number_key("y", &pl, FieldKind::Money));
    assert!(!is_number_key("Ł", &pl, FieldKind::Number));
}

/// A sign of bidi marks only reads as the plain sign; another currency's
/// table symbol is `WrongCurrency`; an own currency the table lacks is
/// read by its code.
#[test]
fn signs_and_currencies_at_the_edges() {
    let de = locale("de_DE");
    let bidi_minus = kui_locale::LocaleBuilder::from_raw(fixture("de_DE").raw)
        .signs("\u{200e}", "+")
        .build()
        .0;
    let typed = NumberParse::typed();
    assert_eq!(
        parse_number("\u{0}5", &bidi_minus, typed),
        Err(ParseError::Character { at: 0 })
    );
    assert!(!is_number_key("\u{0}", &bidi_minus, FieldKind::Number));
    assert_eq!(
        parse_number("-5", &bidi_minus, typed).map(|p| p.value),
        Ok(Fixed::new(-5, 0))
    );
    assert_eq!(
        parse_number("1.234,56 ₹", &de, typed.money(EUR)),
        Err(ParseError::WrongCurrency { at: 9 })
    );
    let zzz = Currency::code(*b"ZZZ");
    let unlisted = kui_locale::LocaleBuilder::from_raw(fixture("de_DE").raw)
        .currency(zzz)
        .build()
        .0;
    assert_eq!(unlisted.currency_info(zzz), None);
    assert_eq!(
        parse_number("12,5 ZZZ", &unlisted, typed.money(zzz)).map(|p| (p.value, p.currency)),
        Ok((Fixed::new(125, 1), Some(zzz)))
    );
}

/// The locale's own signs are kept (ar_EG's carry U+061C) and read.
#[test]
fn arabic_signs_and_digits_read_back() {
    let ar = locale("ar_EG");
    assert_eq!(ar.minus(), "\u{61c}-");
    assert_eq!(ar.percent(), "٪\u{61c}");
    let text = "\u{61c}-١٬٢٣٤٫٥";
    assert_eq!(
        parse_number(text, &ar, NumberParse::typed()).map(|p| p.value),
        Ok(Fixed::new(-12_345, 1))
    );
    assert_eq!(
        parse_number("١٢٫٥٪\u{61c}", &ar, NumberParse::typed()).map(|p| p.value),
        Ok(Fixed::new(125, 3))
    );
}

/// Typed under the Arabic marks (U+066B, U+066C), `.` and `,` take the same
/// roles, as a Latin layout types them: with ASCII or Arabic digits, with
/// the locale's signs, part-typed, and as keys. One number that mixes the
/// two kinds is refused.
#[test]
fn latin_marks_under_arabic_ones() {
    let ar = locale("ar_EG");
    let typed = NumberParse::typed();
    let value = |text: &str| parse_number(text, &ar, typed).map(|p| p.value);
    for (text, raw) in [
        ("12.5", 125),
        ("1,234.5", 12_345),
        ("١,٢٣٤.٥", 12_345),
        ("١٬٢٣٤٫٥", 12_345),
        ("\u{61c}-12.5", -125),
    ] {
        assert_eq!(value(text), Ok(Fixed::new(raw, 1)), "{text:?}");
    }
    // A mix is refused where the reading that got furthest fails: at the
    // mark of the other kind.
    assert_eq!(value("1٬234.5"), Err(ParseError::Character { at: 6 }));
    assert_eq!(value("1,234٫5"), Err(ParseError::Character { at: 5 }));
    // A number typed with Latin marks reads as en_US reads it, its errors
    // and their places included.
    let en = locale("en_US");
    for text in [
        "12.5",
        "1,234.5",
        "1.2.3",
        "1,23,4",
        "1,234,5",
        "1,2.5",
        "12,345.678",
        "99999999999999999999.5",
    ] {
        assert_eq!(
            value(text),
            parse_number(text, &en, typed).map(|p| p.value),
            "{text:?}"
        );
    }
    assert_eq!(value("1.2.3"), Err(ParseError::TwoDecimals { at: 3 }));
    assert_eq!(value("99999999999999999999.5"), Err(ParseError::Overflow));
    // With the Arabic marks the Arabic pair's own failure stands.
    assert_eq!(value("99999999999999999999٫5"), Err(ParseError::Overflow));
    // Marks the caller names are the only ones read.
    let arabic = typed.marks(Marks {
        decimal: '\u{66b}',
        grouping: Some('\u{66c}'),
    });
    assert_eq!(
        parse_number("12.5", &ar, arabic),
        Err(ParseError::Character { at: 2 })
    );
    for text in ["12.", "1,234.", "1,", "."] {
        assert_eq!(
            check_partial(text, &ar, typed),
            Partial::Incomplete,
            "{text:?}"
        );
    }
    assert_eq!(
        check_partial("1٬234.", &ar, typed),
        Partial::Invalid { at: 6 }
    );
    for key in [".", ",", "1.5"] {
        assert!(is_number_key(key, &ar, FieldKind::Number), "{key:?}");
    }
    // Only the Arabic pair has a Latin stand-in.
    assert!(!is_number_key(
        "\u{66b}",
        &locale("de_DE"),
        FieldKind::Number
    ));
    assert!(!is_number_key("'", &ar, FieldKind::Number));
}

/// A column whose one mark has three digits after it is decided when the
/// digits before it cannot be a group's: a leading zero, or more than
/// three. One to three digits with no leading zero stay ambiguous.
#[test]
fn a_column_of_ratios_decides_its_marks() {
    let decimal = |mark| {
        Some(Marks {
            decimal: mark,
            grouping: None,
        })
    };
    assert_eq!(detect_marks(&["0.125", "0.375"]), decimal('.'));
    assert_eq!(detect_marks(&["０.１２５"]), decimal('.'), "fullwidth");
    // Only an ASCII or fullwidth zero is read as one.
    assert_eq!(detect_marks(&["٠.١٢٥"]), None);
    assert_eq!(detect_marks(&["1234.567"]), decimal('.'));
    assert_eq!(detect_marks(&["-0,125"]), decimal(','));
    assert_eq!(detect_marks(&["1.234", "5.678"]), None);
    assert_eq!(detect_marks(&["123.456"]), None);
    assert_eq!(detect_marks(&["100.000"]), None);
    assert_eq!(detect_marks(&["0.125", "1,5"]), None);
}

/// A currency whose symbol holds a bare symbol (en_US's `CA$`) is read
/// from the bare one too; a symbol that starts with a bidi mark matches
/// the same text written without it.
#[test]
fn bare_and_bidi_led_symbols_read_as_their_currency() {
    let en = locale("en_US");
    let cad = Currency::code(*b"CAD");
    let typed = NumberParse::typed();
    assert_eq!(
        en.currency_info(cad).map(|info| info.symbol),
        Some("CA$"),
        "anchor: the fixture's symbol"
    );
    let read = |text: &str, loc: &Locale, currency| {
        parse_number(text, loc, typed.money(currency)).map(|p| (p.value, p.currency))
    };
    for text in ["CA$5", "$5", "5 $", "CAD 5", "ca$ 5"] {
        assert_eq!(
            read(text, &en, cad),
            Ok((Fixed::new(5, 0), Some(cad))),
            "{text:?}"
        );
    }
    assert_eq!(read("$5", &en, USD), Ok((Fixed::new(5, 0), Some(USD))));
    let xbb = Currency::code(*b"XBB");
    let led = kui_locale::LocaleBuilder::from_raw(fixture("de_DE").raw)
        .currency(xbb)
        .add_currency(xbb, "\u{200f}XB", 2, [false, false])
        .build()
        .0;
    for text in ["XB 5", "5 xb", "\u{200f}XB 5"] {
        assert_eq!(
            read(text, &led, xbb),
            Ok((Fixed::new(5, 0), Some(xbb))),
            "{text:?}"
        );
    }
}

/// Another currency written is `WrongCurrency` to a parse, and no more than
/// a character to `check_partial`, at the same place.
#[test]
fn another_currency_mid_entry_is_invalid_where_it_starts() {
    let de = locale("de_DE");
    let money = NumberParse::typed().money(EUR);
    for (text, at) in [("1.234,56 ₹", 9), ("1,5 USD", 4), ("12 $", 3)] {
        assert_eq!(
            parse_number(text, &de, money),
            Err(ParseError::WrongCurrency { at }),
            "{text:?}"
        );
        assert_eq!(
            check_partial(text, &de, money),
            Partial::Invalid { at },
            "{text:?}"
        );
    }
}

/// Texts from the parser's grammar (§3.8), not from the formatter: a sign
/// or an open parenthesis, the currency's symbol or code before or after
/// the body with or without a space, a body that may start with its
/// decimal mark, grouped in threes or twos, a percent sign, each part from
/// the locale's own signs and marks and the ASCII ones. In every fixture,
/// each prefix of each text that reads as a number is a number or may
/// become one.
#[test]
fn grammar_prefixes_never_invalid() {
    // `D` stands for a decimal mark, `G` for a grouping mark.
    let bodies = [
        "5",
        "1234",
        "D5",
        "0D25",
        "1G234",
        "1G234D56",
        "12G34G567D8",
        "1G234G567",
    ];
    let (mut valid, mut checked) = (0, 0);
    let mut failed = Vec::new();
    for id in FIXTURE_IDS {
        let loc = locale(id);
        let currency = loc.currency();
        let letters = currency.letters();
        let code = std::str::from_utf8(&letters).unwrap_or_default();
        let symbol = loc.currency_info(currency).map_or("", |info| info.symbol);
        let mut affixes: Vec<(String, String, bool)> = vec![(String::new(), String::new(), false)];
        for token in [symbol, code].into_iter().filter(|t| !t.is_empty()) {
            for space in ["", " "] {
                affixes.push((format!("{token}{space}"), String::new(), true));
                affixes.push((String::new(), format!("{space}{token}"), true));
            }
        }
        for percent in ["%", loc.percent()] {
            affixes.push((String::new(), percent.to_owned(), false));
        }
        let mut decimals = vec![loc.decimal(), '.', ','];
        let mut groupings = vec![loc.grouping(), '.', ',', ' '];
        decimals.dedup();
        groupings.dedup();
        let mut texts = std::collections::BTreeSet::new();
        for body in bodies {
            for &d in &decimals {
                for &g in groupings.iter().filter(|&&g| g != d) {
                    let body: String = body
                        .chars()
                        .map(|c| match c {
                            'D' => d,
                            'G' => g,
                            c => c,
                        })
                        .collect();
                    for sign in ["", "-", loc.minus(), "("] {
                        let close = if sign == "(" { ")" } else { "" };
                        for (before, after, money) in &affixes {
                            texts.insert((format!("{sign}{before}{body}{after}{close}"), *money));
                        }
                    }
                }
            }
        }
        for (text, money) in &texts {
            let opts = if *money {
                NumberParse::typed().money(currency)
            } else {
                NumberParse::typed()
            };
            if !matches!(check_partial(text, &loc, opts), Partial::Valid(_)) {
                continue;
            }
            valid += 1;
            for (end, _) in text.char_indices().skip(1) {
                let partial = check_partial(&text[..end], &loc, opts);
                checked += 1;
                if matches!(partial, Partial::Invalid { .. }) && failed.len() < 20 {
                    failed.push(format!(
                        "{id}: {:?} of {text:?} is {partial:?}",
                        &text[..end]
                    ));
                }
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
    assert!(valid > 5_000, "anchor: {valid} texts read as numbers");
    assert!(checked > 30_000, "anchor: {checked} prefixes");
}
