//! Test 12, the numbers' part (design note §9): formatting allocates
//! nothing. 100,000 figures and their UTF-8, after the locales are made,
//! count 0 allocations on this thread: numbers, money, accounting,
//! percentages, compact values and floats, in seven locales and `ascii`
//! (every locale with every case), both signs, 1 to 19 digits, every sign,
//! rounding and currency display, rounded zeros and compact values under a
//! thousand; so do 100,000 parses and partial checks, and 100,000 folded
//! searches and comparisons, and 100,000 dates, times, date figures, date
//! parts and relative days, each date read back. And §6.1's memory row: a locale's heap stays within
//! 24 KB.

use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::fold::{self, Needle};
use kui_locale::testing::{FIXTURE_IDS, fixture};
use kui_locale::{
    CivilDate, CivilDateTime, Currency, CurrencyDisplay, DateForm, DateParse, DatePart, Fixed, Fmt,
    Locale, NumberParse, Round, Sign, UTF8_MAX, check_partial, date, date_figure, date_parts,
    date_range, parse_date, parse_number, relative_day,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

#[test]
fn nothing_allocates() {
    // The control: the counter counts this thread's allocations.
    let start = Snapshot::now();
    drop(std::hint::black_box(Box::new(7_u64)));
    let boxed = Snapshot::now().since(start);
    assert_eq!((boxed.allocs(), boxed.deallocs()), (1, 1), "control");

    let locales: Vec<Locale> = [
        "en_US", "de_DE", "en_IN", "ar_EG", "fr_FR", "nl_NL", "fi_FI",
    ]
    .map(|id| Locale::from_raw(&fixture(id).raw).0)
    .into();
    let ascii = Locale::ascii();
    let codes = [
        *b"USD", *b"EUR", *b"JPY", *b"KWD", *b"CHF", *b"INR", *b"ZZZ",
    ]
    .map(Currency::code);
    let mut out = [0_u8; UTF8_MAX];
    let mut written = 0;
    let (mut negatives, mut rounded_zeros, mut small_compacts, mut floats) = (0, 0, 0, 0);
    let mut compact_amounts = 0;
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;

    let start = Snapshot::now();
    for i in 0..100_000_usize {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        // The width, the digits, the sign and the scale from separate bits.
        let width = 1 + (seed % 19) as u32;
        let magnitude = (seed.rotate_left(17) % 10_u64.pow(width)).min(i64::MAX as u64) as i64;
        let raw = if (seed >> 40) & 1 == 1 {
            -magnitude
        } else {
            magnitude
        };
        let value = Fixed::new(raw, ((seed >> 50) % 5) as u8);
        // Every locale meets every case: 8 locales by 6 cases.
        let locale = locales.get((i / 6) % 8).unwrap_or(&ascii);
        let currency = codes[(i / 48) % codes.len()];
        let display = [
            CurrencyDisplay::Symbol,
            CurrencyDisplay::Code,
            CurrencyDisplay::Hidden,
        ][(i / 48) % 3];
        let case = i % 6;
        let fmt = match case {
            0 => Fmt::number(value).decimals(0, 3).sign(Sign::Always),
            1 => Fmt::money(value, currency)
                .sign(Sign::Never)
                .round(Round::Down)
                .currency_display(display),
            2 => Fmt::money(value, currency)
                .accounting()
                .round(Round::HalfUp)
                .currency_display(display),
            3 => Fmt::percent(value).decimals(0, 0).round(Round::Up),
            // Half the fifth case's blocks of 48 are compact money, on the
            // bit the sixth case splits on.
            4 if (i / 48) % 2 == 0 => Fmt::compact(value),
            4 => Fmt::compact_money(value, currency).currency_display(display),
            // Half the sixth case's blocks of 48 (one bit the locale and the
            // case do not use) are floats; the other half money with every
            // currency display.
            _ if (i / 48) % 2 == 0 => {
                floats += 1;
                Fmt::from_f64(raw as f64 / 1e4, (i / 6 % 5) as u8)
            }
            _ => Fmt::money(value, currency)
                .currency_display(display)
                .grouping(false),
        };
        let figure = std::hint::black_box(fmt.figure(locale));
        let utf8 = figure.write_utf8(&mut out);
        written += utf8.len();
        // Compact money that took a letter (en_US's).
        let lettered = matches!(utf8.as_bytes().last(), Some(b'K' | b'M' | b'B' | b'T'));
        compact_amounts += usize::from(case == 4 && (i / 48) % 2 == 1 && lettered);
        let zero_body = figure.body().iter().all(|c| !(b'1'..=b'9').contains(c));
        negatives += usize::from(raw < 0 && case != 1 && !zero_body);
        rounded_zeros += usize::from(raw != 0 && zero_body && figure.body() != b"--");
        small_compacts += usize::from(case == 4 && raw != 0 && magnitude < 1000);
    }
    let counts = Snapshot::now().since(start);
    assert!(written > 100_000, "every figure was written");
    assert!(
        negatives > 1000
            && rounded_zeros > 100
            && small_compacts > 100
            && compact_amounts > 100
            && floats > 1000,
        "{negatives} negatives, {rounded_zeros} rounded zeros, {small_compacts} compacts under \
         1,000, {compact_amounts} compact amounts, {floats} floats"
    );
    assert_eq!(
        (counts.allocs(), counts.deallocs()),
        (0, 0),
        "100,000 figures and their UTF-8"
    );
}

/// The parsers allocate nothing: typed and pasted numbers, money with and
/// without a symbol, a wrong currency, every prefix while typing.
#[test]
fn parsing_allocates_nothing() {
    let locales: Vec<Locale> = ["de_DE", "en_US", "en_IN", "ar_EG", "fr_FR"]
        .map(|id| Locale::from_raw(&fixture(id).raw).0)
        .into();
    let eur = Currency::code(*b"EUR");
    let texts: Vec<(String, usize)> = locales
        .iter()
        .enumerate()
        .flat_map(|(i, loc)| {
            [
                Fmt::money(Fixed::new(-123_456, 2), loc.currency())
                    .figure(loc)
                    .to_string(),
                Fmt::number(Fixed::new(123_456_789, 3))
                    .figure(loc)
                    .to_string(),
                Fmt::percent(Fixed::new(125, 3)).figure(loc).to_string(),
                "1,234.56 $".to_owned(),
                "1.23,4 €".to_owned(),
                "1.234,56 eur".to_owned(),
                "12,30 ＥＵＲ".to_owned(),
            ]
            .map(|t| (t, i))
        })
        .collect();
    let mut read = 0_u64;
    let start = Snapshot::now();
    for i in 0..100_000_usize {
        let (text, l) = &texts[i % texts.len()];
        let loc = &locales[*l];
        let opts = match i % 3 {
            0 => NumberParse::typed(),
            1 => NumberParse::pasted().money(eur),
            _ => NumberParse::typed().money(loc.currency()),
        };
        read += u64::from(std::hint::black_box(parse_number(text, loc, opts)).is_ok());
        let end = text
            .char_indices()
            .nth(i % 7)
            .map_or(text.len(), |(at, _)| at);
        std::hint::black_box(check_partial(&text[..end], loc, opts));
    }
    let counts = Snapshot::now().since(start);
    assert!(read > 10_000, "most texts read back: {read}");
    assert_eq!(
        (counts.allocs(), counts.deallocs()),
        (0, 0),
        "100,000 parses and partial checks"
    );
}

/// Search folding allocates nothing (§3.9): a query folded into a
/// `Needle`, found or not in ASCII and other texts, and texts compared
/// folded, through expansions (`ß`, `ﬁ`), marks and fullwidth letters.
#[test]
fn folding_allocates_nothing() {
    const TEXTS: [&str; 12] = [
        "Café de Flore",
        "CAFE\u{301} DE FLORE",
        "Straße 12",
        "STRASSE",
        "ﬁle ﬂow",
        "ＡＢＣ ａｂｃ",
        "plain ascii text with no marks at all",
        "Zebra",
        "apple",
        "йод Ёлка",
        "กินข้าว",
        "\u{f40}\u{f73} か\u{3099}",
    ];
    const QUERIES: [&str; 8] = ["cafe", "strasse", "fi", "abc", "zebra", "иод", "กิน", "no"];
    let (mut found, mut equal, mut before) = (0, 0, 0);
    let start = Snapshot::now();
    for i in 0..100_000_usize {
        let text = TEXTS[i % TEXTS.len()];
        let other = TEXTS[(i / TEXTS.len()) % TEXTS.len()];
        let query = QUERIES[(i / 7) % QUERIES.len()];
        let needle = std::hint::black_box(Needle::new(query));
        found += usize::from(needle.is_some_and(|n| n.found_in(text)));
        equal += usize::from(fold::eq(text, other));
        before += usize::from(fold::cmp(text, other).is_lt());
        std::hint::black_box(fold::chars(text).count());
    }
    let counts = Snapshot::now().since(start);
    assert!(
        found > 1000 && equal > 1000 && before > 1000,
        "{found} {equal} {before}"
    );
    assert_eq!(
        (counts.allocs(), counts.deallocs()),
        (0, 0),
        "100,000 folded searches and comparisons"
    );
}

/// Test 12, the dates' part: every form, its figure where it has one, its
/// parts, relative days and the form read back with `parse_date`, across eight
/// locales and 1970 to 2262, allocate nothing; so do years past 9999 and
/// before Christ, and forms that fell back to ISO 8601 (written at run
/// time).
#[test]
fn dates_allocate_nothing() {
    let locales: Vec<Locale> = [
        "en_US", "de_DE", "ar_EG", "ko_KR", "ru_RU", "th_TH", "fi_FI", "ja_JP",
    ]
    .map(|id| Locale::from_raw(&fixture(id).raw).0)
    .into();
    let mut raw = fixture("en_US").raw;
    for (key, pattern) in &mut raw.patterns {
        if ["date.short", "date.medium", "time.short"].contains(&key.as_str()) {
            "w".clone_into(pattern);
        }
    }
    let iso = Locale::from_raw(&raw).0;
    let ascii = Locale::ascii();
    let mut out = [0_u8; UTF8_MAX];
    let (mut written, mut figures, mut relative, mut parsed, mut parts, mut ranges) =
        (0, 0, 0, 0, 0, 0);
    let mut names = |at, form, locale: &Locale| {
        let mut bytes = 0;
        for part in date_parts(at, form, locale) {
            parts += 1;
            if let DatePart::Name { list, index } = part {
                bytes += locale.date_name(list, index).len();
            }
        }
        bytes
    };
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let start = Snapshot::now();
    for i in 0..100_000_usize {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let at = CivilDateTime::from_local_ns((seed >> 2) as i64);
        let locale = &locales[i % locales.len()];
        let form = DateForm::ALL[(i / locales.len()) % DateForm::ALL.len()];
        let text = date(at, form, locale);
        written += std::hint::black_box(&text).len();
        let read = parse_date(text.as_str(), locale, DateParse::new(at.date()));
        parsed += u32::from(std::hint::black_box(read).is_ok());
        written += names(at, form, locale);
        if let Some(figure) = date_figure(at, form, locale) {
            figures += 1;
            written += figure.write_utf8(&mut out).len();
        }
        let today = CivilDateTime::from_local_ns(
            (seed >> 2) as i64 + (seed % 61) as i64 * 86_400_000_000_000,
        );
        if let Some(words) = relative_day(at.date(), today.date(), locale) {
            relative += 1;
            written += words.len();
        }
        let range_loc = if i % 9 == 8 { &ascii } else { locale };
        let other = match i % 5 {
            0 => at.date(),
            1 => today.date(),
            _ => CivilDateTime::from_local_ns(
                (seed >> 2) as i64 + ((seed >> 20) % 500) as i64 * 86_400_000_000_000,
            )
            .date(),
        };
        let (a, b) = if i % 11 == 0 {
            (other, at.date())
        } else {
            (at.date(), other)
        };
        let r = date_range(a, b, form, range_loc);
        ranges += 1;
        written += std::hint::black_box(&r).len();
    }
    for (i, year) in [12_026, -43].into_iter().cycle().take(240).enumerate() {
        let at = CivilDateTime::new(CivilDate::new(year, 9, 30).unwrap(), 15, 4, 0, 0).unwrap();
        let locale = if i % 3 == 0 {
            &iso
        } else {
            &locales[i % locales.len()]
        };
        written += std::hint::black_box(date(at, DateForm::ALL[i % 12], locale)).len();
        written += names(at, DateForm::ALL[i % 12], locale);
        let b = CivilDate::new(year, 10, 5).unwrap();
        written +=
            std::hint::black_box(date_range(at.date(), b, DateForm::ALL[i % 12], locale)).len();
    }
    let counts = Snapshot::now().since(start);
    assert!(
        written > 100_000
            && figures > 10_000
            && relative > 10_000
            && parsed > 10_000
            && ranges == 100_000,
        "{written} {figures} {relative} {parsed} {ranges}"
    );
    assert!(parts > 200_000, "{parts}");
    assert_eq!(
        (counts.allocs(), counts.deallocs()),
        (0, 0),
        "100,000 dates, figures, parts, relative days, ranges and parses"
    );
}

/// §6.1's memory row: each fixture's `Locale` (its own bytes and what it
/// keeps on the heap once made: the bytes it allocated less those it
/// freed) is within 24 KB.
#[test]
fn a_locale_keeps_at_most_24_kb() {
    const BOUND: u64 = 24 * 1024;
    let mut most = (0, "");
    for id in FIXTURE_IDS {
        let raw = fixture(id).raw;
        let start = Snapshot::now();
        let locale = std::hint::black_box(Locale::from_raw(&raw).0);
        let counts = Snapshot::now().since(start).region(0);
        let kept = counts.alloc_bytes - counts.dealloc_bytes + size_of::<Locale>() as u64;
        drop(locale);
        println!("{id}: {kept} bytes kept");
        assert!(kept <= BOUND, "{id}: {kept} bytes past {BOUND}");
        most = most.max((kept, id));
    }
    println!("most: {} ({} bytes)", most.1, most.0);
}
