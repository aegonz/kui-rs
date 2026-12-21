//! The number formatter against the OS and against itself (design note
//! §9): every fixture's goldens reproduced byte for byte (test 8, numbers),
//! bodies that decode back to their value under the raw facts' grouping
//! (test 2's formatting half; L2 adds the parser), the limits of `i64`
//! (test 5's formatting half), minor units and rounding (test 6), the
//! accounting affixes and the rounded zero (test 7), compact values
//! (decision 8), the named fallbacks, and the currency table's 64 KB of
//! text.

use std::sync::Arc;

use kui_locale::samples::{MONEY, MONEY_CODES, NUMBERS, PERCENTS};
use kui_locale::testing::{FIXTURE_IDS, fixture};
use kui_locale::{
    Currency, CurrencyDisplay, DigitSystem, Fallbacks, Figure, Fixed, Fmt, Locale, NumberStyle,
    RawFacts, Round, Sign, UTF8_MAX,
};

const USD: Currency = Currency::code(*b"USD");
const EUR: Currency = Currency::code(*b"EUR");
const JPY: Currency = Currency::code(*b"JPY");
const KWD: Currency = Currency::code(*b"KWD");
const CHF: Currency = Currency::code(*b"CHF");
const CAD: Currency = Currency::code(*b"CAD");
const INR: Currency = Currency::code(*b"INR");

const fn fx(raw: i64, scale: u8) -> Fixed {
    Fixed::new(raw, scale)
}

fn locale(id: &str) -> Locale {
    let (locale, fallbacks) = Locale::from_raw(&fixture(id).raw);
    assert!(fallbacks.is_empty(), "{id}: {fallbacks:?}");
    locale
}

fn text(fmt: Fmt, locale: &Locale) -> String {
    fmt.figure(locale).to_string()
}

/// Test 8, numbers: every fixture's `Locale::from_raw` writes its goldens
/// for the decimal, percent, money and accounting samples byte for byte,
/// with no fallback taken.
#[test]
fn goldens_match() {
    let mut checked = 0;
    for id in FIXTURE_IDS {
        let fixture = fixture(id);
        let locale = locale(id);
        let mut check = |key: String, figure: Figure| {
            let want = fixture
                .goldens
                .get(&key)
                .unwrap_or_else(|| panic!("{id}: no {key}"));
            assert_eq!(&figure.to_string(), want, "{id}: {key}");
            checked += 1;
        };
        for (i, s) in NUMBERS.iter().enumerate() {
            let fmt = Fmt::number(s.value).decimals(s.decimals, s.decimals);
            check(format!("decimal.{i}"), fmt.figure(&locale));
        }
        for (i, s) in PERCENTS.iter().enumerate() {
            let fmt = Fmt::percent(s.value).decimals(s.decimals, s.decimals);
            check(format!("percent.{i}"), fmt.figure(&locale));
        }
        let own = fixture.raw.currency.as_str();
        let mut codes: Vec<&str> = MONEY_CODES.to_vec();
        if !own.is_empty() && !codes.contains(&own) {
            codes.push(own);
        }
        for code in codes {
            let currency = Currency::parse(code).unwrap();
            for (i, &value) in MONEY.iter().enumerate() {
                let money = Fmt::money(value, currency);
                check(format!("money.{code}.{i}"), money.figure(&locale));
                check(
                    format!("accounting.{code}.{i}"),
                    money.accounting().figure(&locale),
                );
            }
        }
    }
    // 22 fixtures × (numbers, percentages, two money styles in the seven
    // codes) and the own currencies past the seven: KRW (twice: ko_KR and
    // its ISO 8601 calendar), RUB, SEK, THB, CAD, EGP, SAR.
    let per = NUMBERS.len() + PERCENTS.len() + 2 * MONEY.len() * MONEY_CODES.len();
    assert_eq!(checked, 22 * per + 8 * 2 * MONEY.len());
}

/// A small, fixed random source.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// The body's whole digits are grouped as the raw facts say: `primary`
/// next to the decimal mark, `secondary` (or `primary`) further out, and
/// only when there are at least `primary + minimum` of them. `what` names
/// the case, built only when a check fails.
fn check_groups(
    body: &[u8],
    grouping: u8,
    raw: &RawFacts,
    style: NumberStyle,
    what: &dyn Fn() -> String,
) {
    let facts = &raw.styles[style as usize];
    let (primary, secondary) = (facts.grouping_size as usize, facts.secondary_grouping_size);
    let secondary = if secondary == 0 {
        primary
    } else {
        secondary as usize
    };
    let groups = || body.split(|&c| c == grouping);
    let digits = body.len() + 1 - groups().count();
    let minimum = raw.minimum_grouping_digits.max(1) as usize;
    if digits < primary + minimum {
        assert_eq!(groups().count(), 1, "{}: grouped below the minimum", what());
        return;
    }
    let last = groups().count() - 1;
    for (i, group) in groups().enumerate() {
        let size = if i == last { primary } else { secondary };
        if i == 0 {
            assert!((1..=size).contains(&group.len()), "{}: first group", what());
        } else {
            assert_eq!(group.len(), size, "{}: group {i}", what());
        }
    }
}

/// Test 2, the formatting half: in every fixture and style, 100,000 random
/// values (scale 0 to 4, up to 19 digits within `i64`, both signs) shown
/// at their own decimals write a body whose digits decode back to the
/// value, grouped as the raw facts say, with the decimal mark where the
/// figure says, the affixes of the value's sign, and, written out, the raw
/// facts' own digits and marks; a percentage past `i64` once in hundredths
/// is `--`. L2's parser closes the loop with as many a fixture and style.
#[test]
fn format_round_trip() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for id in FIXTURE_IDS {
        let fixture = fixture(id);
        let raw = &fixture.raw;
        let locale = locale(id);
        let own = Currency::parse(&raw.currency).unwrap_or(USD);
        for style in NumberStyle::ALL {
            let money = matches!(style, NumberStyle::Currency | NumberStyle::Accounting);
            let make = |value: Fixed| {
                let scale = value.scale;
                match style {
                    NumberStyle::Decimal => Fmt::number(value).decimals(scale, scale),
                    NumberStyle::Percent => {
                        let shown = scale.saturating_sub(2);
                        Fmt::percent(value).decimals(shown, shown)
                    }
                    NumberStyle::Currency => Fmt::money(value, own).decimals(scale, scale),
                    NumberStyle::Accounting => {
                        Fmt::money(value, own).accounting().decimals(scale, scale)
                    }
                }
            };
            let signs = [-1, 1].map(|sign| {
                let figure = make(fx(sign, 0)).figure(&locale);
                (figure.prefix().to_owned(), figure.suffix().to_owned())
            });
            let (decimal_mark, grouping_mark) = if money {
                (&raw.currency_decimal, &raw.currency_grouping)
            } else {
                (&raw.decimal, &raw.grouping)
            };
            let grouping_code = figure_code(&locale, money);
            let mut want = String::new();
            let mut out = [0_u8; UTF8_MAX];
            for _ in 0..100_000 {
                let digits = 1 + rng.below(19) as u32;
                let low = 10_u64.pow(digits - 1);
                let magnitude = (low + rng.below(9 * low)).min(i64::MAX as u64) as i64;
                let magnitude = if rng.below(8) == 0 { 0 } else { magnitude };
                let raw_value = if rng.below(2) == 0 {
                    -magnitude
                } else {
                    magnitude
                };
                let value = fx(raw_value, rng.below(5) as u8);
                let figure = make(value).figure(&locale);
                // Built only when a check fails.
                let what = || format!("{id} {style:?} {value:?} {figure:?}");
                if style == NumberStyle::Percent
                    && raw_value
                        .checked_mul(10_i64.pow(u32::from(2 - value.scale.min(2))))
                        .is_none()
                {
                    assert_eq!(figure, Figure::PLACEHOLDER, "{}", what());
                    continue;
                }
                let body = figure.body();

                // The decimal mark where the figure says, the whole digits
                // grouped as the raw facts say.
                let at = figure.decimal_at();
                let (whole, fraction) = body.split_at(at);
                let shown = if style == NumberStyle::Percent {
                    value.scale.saturating_sub(2)
                } else {
                    value.scale
                };
                assert_eq!(
                    fraction.len(),
                    if shown > 0 { 1 + shown as usize } else { 0 },
                    "{}",
                    what()
                );
                check_groups(whole, grouping_code, raw, style, &what);

                // The digits decode back to the value (a percentage is the
                // ratio × 100).
                let decoded: i128 = body
                    .iter()
                    .filter(|c| c.is_ascii_digit())
                    .fold(0, |n, &c| n * 10 + i128::from(c - b'0'));
                let mut expect = i128::from(raw_value.unsigned_abs());
                if style == NumberStyle::Percent && value.scale < 2 {
                    expect *= 10_i128.pow(u32::from(2 - value.scale));
                }
                assert_eq!(decoded, expect, "{}", what());

                // The affixes of the value's sign.
                let sign = usize::from(raw_value >= 0);
                assert_eq!(
                    (figure.prefix(), figure.suffix()),
                    (signs[sign].0.as_str(), signs[sign].1.as_str()),
                    "{}",
                    what()
                );

                // Written out: the raw facts' digits and marks.
                want.clear();
                want.push_str(figure.prefix());
                for &c in body {
                    match c {
                        b'0'..=b'9' => want.push_str(&raw.digits[usize::from(c - b'0')]),
                        _ if c == grouping_code => want.push_str(grouping_mark),
                        _ => want.push_str(decimal_mark),
                    }
                }
                want.push_str(figure.suffix());
                assert_eq!(figure.write_utf8(&mut out), want, "{}", what());
            }
        }
    }
}

/// The body code a locale's grouping mark is written as: the one code of a
/// grouped figure that is not a digit.
fn figure_code(locale: &Locale, money: bool) -> u8 {
    let figure = if money {
        Fmt::money(fx(1_234_567, 0), USD).decimals(0, 0)
    } else {
        Fmt::number(fx(1_234_567, 0))
    }
    .figure(locale);
    let code = figure.body().iter().find(|c| !c.is_ascii_digit());
    *code.expect("1,234,567 is grouped in every fixture")
}

/// Test 5, the formatting half: `i64::MIN` and `MAX` at scales 0 and 18;
/// past `i64` once rounded, a scale past 18, a float that is no number:
/// `--`.
#[test]
fn limits() {
    let en = locale("en_US");
    let number = |raw, scale| text(Fmt::number(fx(raw, scale)), &en);
    assert_eq!(number(i64::MAX, 0), "9,223,372,036,854,775,807");
    assert_eq!(number(i64::MIN, 0), "-9,223,372,036,854,775,808");
    assert_eq!(number(i64::MAX, 18), "9.223372036854775807");
    assert_eq!(number(i64::MIN, 18), "-9.223372036854775808");
    assert_eq!(number(1, 18), "0.000000000000000001");
    let en_in = locale("en_IN");
    assert_eq!(
        text(Fmt::number(fx(i64::MIN, 0)), &en_in),
        "-92,23,37,20,36,85,47,75,808"
    );
    // Past i64 once rounded or scaled.
    assert_eq!(text(Fmt::number(fx(i64::MAX, 0)).decimals(1, 1), &en), "--");
    assert_eq!(text(Fmt::number(fx(i64::MIN, 0)).decimals(1, 1), &en), "--");
    assert_eq!(
        text(Fmt::number(fx(1, 0)).decimals(18, 18), &en),
        "1.000000000000000000"
    );
    assert_eq!(text(Fmt::number(fx(10, 0)).decimals(18, 18), &en), "--");
    assert_eq!(text(Fmt::percent(fx(i64::MAX, 0)), &en), "--");
    assert_eq!(
        text(Fmt::percent(fx(i64::MAX, 2)), &en),
        "9,223,372,036,854,775,807%"
    );
    assert_eq!(text(Fmt::money(fx(i64::MAX, 0), USD), &en), "--");
    assert_eq!(
        text(Fmt::money(fx(i64::MAX, 2), USD), &en),
        "$92,233,720,368,547,758.07"
    );
    assert_eq!(text(Fmt::compact(fx(i64::MAX, 0)), &en), "9,223,372T");
    // No number.
    assert_eq!(text(Fmt::number(fx(1, 19)), &en), "--");
    assert_eq!(text(Fmt::from_f64(f64::NAN, 2), &en), "--");
    assert_eq!(text(Fmt::from_f64(f64::INFINITY, 0), &en), "--");
    assert_eq!(text(Fmt::from_f64(1e300, 0), &en), "--");
    assert_eq!(text(Fmt::from_f64(9.3e18, 0), &en), "--");
    assert_eq!(
        text(Fmt::from_f64(-9.2e18, 0), &en),
        "-9,200,000,000,000,000,000"
    );
    // One half-even rounding of the float.
    assert_eq!(text(Fmt::from_f64(2.5, 0), &en), "2");
    assert_eq!(text(Fmt::from_f64(3.5, 0), &en), "4");
    assert_eq!(text(Fmt::from_f64(0.125, 2), &en), "0.12");
    assert_eq!(text(Fmt::from_f64(-1234.5678, 2), &en), "-1,234.57");
    assert_eq!(text(Fmt::from_f64(0.1 + 0.2, 1), &en), "0.3");
}

/// Test 6: each currency's own decimals (JPY 0, USD 2, KWD 3), from the
/// locale's table and, past it, from KUI's; half-even at ties both ways;
/// exact past 15 significant digits, where the OS's double is not; and the
/// other roundings.
#[test]
fn minor_units_and_rounding() {
    let en = locale("en_US");
    assert_eq!([JPY, USD, KWD].map(|c| en.currency_digits(c)), [0, 2, 3]);
    let ascii = Locale::ascii();
    assert_eq!(
        [JPY, USD, KWD, Currency::code(*b"CLF")].map(|c| ascii.currency_digits(c)),
        [0, 2, 3, 2]
    );
    assert_eq!(text(Fmt::money(fx(12_345, 1), JPY), &en), "¥1,234");
    assert_eq!(text(Fmt::money(fx(12_355, 1), JPY), &en), "¥1,236");
    assert_eq!(text(Fmt::money(fx(12_345, 1), USD), &en), "$1,234.50");
    assert_eq!(
        text(Fmt::money(fx(12_345, 1), KWD), &en),
        "KWD\u{a0}1,234.500"
    );
    assert_eq!(text(Fmt::money(fx(12_345, 1), JPY), &ascii), "JPY 1,234");
    assert_eq!(
        text(Fmt::money(fx(1_126, 3), JPY).decimals(2, 2), &en),
        "¥1.13"
    );

    // Half-even at ties, both ways and both signs.
    let two = |raw| text(Fmt::number(fx(raw, 3)).decimals(2, 2), &en);
    assert_eq!(
        [two(2_125), two(2_135), two(-2_125), two(-2_135)],
        ["2.12", "2.14", "-2.12", "-2.14"]
    );
    let none = |raw| text(Fmt::number(fx(raw, 1)).decimals(0, 0), &en);
    assert_eq!(
        [none(5), none(15), none(25), none(-25)],
        ["0", "2", "2", "-2"]
    );

    // Exact past 15 significant digits: the OS's double writes
    // 12,345,678,901,234,570.00 for the first.
    let exact = |raw, scale| text(Fmt::number(fx(raw, scale)).decimals(2, 2), &en);
    assert_eq!(
        exact(1_234_567_890_123_456_789, 2),
        "12,345,678,901,234,567.89"
    );
    assert_eq!(
        exact(1_234_567_890_123_456_785, 3),
        "1,234,567,890,123,456.78"
    );
    assert_eq!(
        exact(1_234_567_890_123_456_795, 3),
        "1,234,567,890,123,456.80"
    );
    assert_eq!(
        exact(1_234_567_890_123_456_786, 3),
        "1,234,567,890,123,456.79"
    );

    // The other roundings.
    let rounded = |raw, round| text(Fmt::number(fx(raw, 3)).decimals(2, 2).round(round), &en);
    assert_eq!(
        [Round::HalfEven, Round::HalfUp, Round::Down, Round::Up].map(|r| rounded(2_125, r)),
        ["2.12", "2.13", "2.12", "2.13"]
    );
    assert_eq!(
        [Round::HalfEven, Round::HalfUp, Round::Down, Round::Up].map(|r| rounded(-2_121, r)),
        ["-2.12", "-2.12", "-2.12", "-2.13"]
    );
    // A number shows its own decimals between the fewest and the most.
    assert_eq!(text(Fmt::number(fx(12_345, 1)), &en), "1,234.5");
    assert_eq!(
        text(Fmt::number(fx(12_345, 1)).decimals(2, 3), &en),
        "1,234.50"
    );
    assert_eq!(
        text(Fmt::number(fx(123_456, 4)).decimals(0, 2), &en),
        "12.35"
    );
    assert_eq!(text(Fmt::percent(fx(123_456, 6)), &en), "12.35%");
    assert_eq!(text(Fmt::percent(fx(1, 0)), &en), "100%");
}

/// Test 7: the accounting affixes are each locale's own (parentheses in
/// en_US, the minus in de_DE, the minus after `€ ` in nl_NL's money), and a
/// value that rounds to zero shows no minus.
#[test]
fn accounting_affixes_and_zero() {
    let en = locale("en_US");
    let de = locale("de_DE");
    let nl = locale("nl_NL");
    let fr_ca = locale("fr_CA");
    let minus = fx(-1_234, 0);
    assert_eq!(
        text(Fmt::money(minus, USD).accounting(), &en),
        "($1,234.00)"
    );
    assert_eq!(text(Fmt::money(minus, USD), &en), "-$1,234.00");
    assert_eq!(
        text(Fmt::money(minus, EUR).accounting(), &de),
        "-1.234,00\u{a0}€"
    );
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), EUR), &nl),
        "€\u{a0}-1.234,50"
    );
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), EUR).accounting(), &nl),
        "(€\u{a0}1.234,50)"
    );
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), CAD).accounting(), &fr_ca),
        "(1\u{a0}234,50\u{a0}$)"
    );
    // A rounded zero: no minus, in any style.
    let zero = fx(-1, 3);
    assert_eq!(text(Fmt::number(zero).decimals(2, 2), &en), "0.00");
    assert_eq!(text(Fmt::money(zero, USD), &en), "$0.00");
    assert_eq!(text(Fmt::money(zero, USD).accounting(), &en), "$0.00");
    assert_eq!(text(Fmt::money(zero, EUR), &de), "0,00\u{a0}€");
    assert_eq!(text(Fmt::percent(fx(-1, 5)).decimals(1, 1), &en), "0.0%");
    assert_eq!(text(Fmt::money(fx(-1, 1), JPY), &en), "¥0");
    // Not zero: the minus stays.
    assert_eq!(text(Fmt::money(fx(-6, 3), USD), &en), "-$0.01");
}

/// The sign and symbol options, and the currency spacing they meet.
#[test]
fn signs_and_symbols() {
    let en = locale("en_US");
    let de = locale("de_DE");
    let fi = locale("fi_FI");
    let ar = locale("ar_EG");
    let fr_ca = locale("fr_CA");
    let de_ch = locale("de_CH");
    let v = fx(12_345, 1);
    let always = |fmt: Fmt, l: &Locale| text(fmt.sign(Sign::Always), l);
    assert_eq!(always(Fmt::number(v), &en), "+1,234.5");
    assert_eq!(always(Fmt::number(fx(0, 0)), &en), "+0");
    assert_eq!(always(Fmt::number(v), &fi), "+1\u{a0}234,5");
    assert_eq!(
        always(Fmt::number(fx(-12_345, 1)), &fi),
        "\u{2212}1\u{a0}234,5"
    );
    assert_eq!(always(Fmt::number(v), &ar), "\u{61c}+١٬٢٣٤٫٥");
    assert_eq!(always(Fmt::money(v, USD), &en), "+$1,234.50");
    assert_eq!(always(Fmt::money(v, USD).accounting(), &en), "+$1,234.50");
    assert_eq!(always(Fmt::percent(fx(125, 3)), &de), "+12,5\u{a0}%");
    assert_eq!(
        text(Fmt::number(fx(-12_345, 1)).sign(Sign::Never), &en),
        "1,234.5"
    );
    // The ISO code in place of the symbol, spaced as letters are.
    assert_eq!(
        text(
            Fmt::money(v, USD).currency_display(CurrencyDisplay::Code),
            &en
        ),
        "USD\u{a0}1,234.50"
    );
    assert_eq!(
        text(
            Fmt::money(v, EUR).currency_display(CurrencyDisplay::Code),
            &de
        ),
        "1.234,50\u{a0}EUR"
    );
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), CHF), &de_ch),
        "CHF-1'234.50"
    );
    assert_eq!(text(Fmt::money(v, CHF), &en), "CHF\u{a0}1,234.50");
    // One choice: the code stays the code until another is made.
    assert_eq!(
        text(
            Fmt::money(v, USD)
                .currency_display(CurrencyDisplay::Code)
                .grouping(false),
            &en
        ),
        "USD\u{a0}1234.50"
    );
    assert_eq!(
        text(
            Fmt::money(v, USD)
                .currency_display(CurrencyDisplay::Code)
                .currency_display(CurrencyDisplay::Symbol),
            &en
        ),
        "$1,234.50"
    );
    // A code that is no text shows as `Currency`'s `Display` does.
    let odd = Currency::code([0xff, 0xfe, 0xfd]);
    assert_eq!(odd.to_string(), "???");
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), odd), &Locale::ascii()),
        "-??? 1,234.50"
    );
    // Nor does one that is text but no code: U+FDFC, the rial sign, would
    // bring a figure right-to-left text its locale does not write.
    let sign = Currency::code([0xef, 0xb7, 0xbc]);
    assert_eq!(sign.to_string(), "???");
    let figure = Fmt::money(fx(12_345, 1), sign).figure(&en);
    assert_eq!(figure.to_string(), "???\u{a0}1,234.50");
    assert!(!figure.has_rtl_affix());
    // No symbol: the spaces beside its place go too.
    assert_eq!(
        text(
            Fmt::money(v, EUR).currency_display(CurrencyDisplay::Hidden),
            &de
        ),
        "1.234,50"
    );
    assert_eq!(
        text(
            Fmt::money(fx(-12_345, 1), USD).currency_display(CurrencyDisplay::Hidden),
            &en
        ),
        "-1,234.50"
    );
    assert_eq!(
        text(
            Fmt::money(fx(-12_345, 1), CAD)
                .accounting()
                .currency_display(CurrencyDisplay::Hidden),
            &fr_ca
        ),
        "(1\u{a0}234,50)"
    );
    // Grouping off.
    assert_eq!(
        text(Fmt::number(fx(1_234_567, 0)).grouping(false), &de),
        "1234567"
    );
}

/// Decision 8: `K M B T` in en_US, en_CA and en_AU (two significant
/// digits, every whole digit kept), the full grouped number elsewhere, an
/// app's own suffixes through the builder.
#[test]
fn compact_values() {
    let en = locale("en_US");
    let compact = |raw, scale, l: &Locale| text(Fmt::compact(fx(raw, scale)), l);
    let cases = [
        (0, "0"),
        (999, "999"),
        (1_000, "1K"),
        (1_234, "1.2K"),
        (1_250, "1.2K"),
        (1_350, "1.4K"),
        (12_345, "12K"),
        (123_456, "123K"),
        (999_499, "999K"),
        (999_950, "1M"),
        (1_234_567, "1.2M"),
        (-1_500_000, "-1.5M"),
        (2_000_000_000, "2B"),
        (3_400_000_000_000, "3.4T"),
        (1_234_000_000_000_000, "1,234T"),
    ];
    for (raw, want) in cases {
        assert_eq!(compact(raw, 0, &en), want, "{raw}");
    }
    assert_eq!(compact(5, 1, &en), "0.5");
    assert_eq!(compact(12_345_678, 2, &en), "123K");
    assert_eq!(
        text(Fmt::compact(fx(1_234_567, 0)).decimals(2, 2), &en),
        "1.23M"
    );
    assert_eq!(
        text(Fmt::compact(fx(1_000_000, 0)).decimals(1, 1), &en),
        "1.0M"
    );
    // A value under a thousand that rounds to one carries, as 1,000 does.
    assert_eq!(text(Fmt::compact(fx(9_996, 1)).decimals(0, 0), &en), "1K");
    assert_eq!(
        text(Fmt::compact(fx(99_996, 2)).decimals(0, 1), &en),
        "1.0K"
    );
    assert_eq!(text(Fmt::compact(fx(1_000, 0)).decimals(0, 0), &en), "1K");
    assert_eq!(text(Fmt::compact(fx(9_994, 1)).decimals(0, 0), &en), "999");
    assert_eq!(text(Fmt::compact(fx(-9_996, 1)).decimals(0, 0), &en), "-1K");
    for id in ["en_CA", "en_AU"] {
        let raw = RawFacts {
            region: id[3..].to_owned(),
            ..fixture("en_US").raw
        };
        assert_eq!(
            text(Fmt::compact(fx(1_234_567, 0)), &Locale::from_raw(&raw).0),
            "1.2M"
        );
    }
    // Elsewhere, the full grouped number at its own decimals.
    for (id, want) in [
        ("en_GB", "1,234,567.5"),
        ("de_DE", "1.234.567,5"),
        ("en_IN", "12,34,567.5"),
        ("en_DE", "1.234.567,5"),
        // A CA region in another language.
        ("fr_CA", "1\u{a0}234\u{a0}567,5"),
    ] {
        assert_eq!(compact(12_345_675, 1, &locale(id)), want, "{id}");
    }
    assert_eq!(Locale::ascii().compact_suffixes(), None);
    // An app's own suffixes, or none.
    let gb = kui_locale::LocaleBuilder::from_raw(fixture("en_GB").raw)
        .compact(Some(["k", "m", "bn", "tn"]))
        .build()
        .0;
    assert_eq!(compact(1_234_567, 0, &gb), "1.2m");
    let us = kui_locale::LocaleBuilder::from_raw(fixture("en_US").raw)
        .compact(None)
        .build()
        .0;
    assert_eq!(compact(1_234_567, 0, &us), "1,234,567");
    // A suffix past the room a figure keeps beside the style's text turns
    // compact numbers off, rather than losing the letter.
    let long = kui_locale::LocaleBuilder::from_raw(fixture("en_US").raw)
        .compact(Some(["thous", "milli", "billio", "trill"]))
        .build()
        .0;
    assert_eq!(long.compact_suffixes(), None);
    assert_eq!(compact(1_234_567, 0, &long), "1,234,567");
    // Below a thousand the number keeps its own decimals.
    assert_eq!(compact(9_999_996, 4, &en), "999.9996");
}

/// Compact money for chart axes: the letter beside the currency where
/// money puts it (en_US `$1.2M`, accounting `($1.5M)`), the currency's
/// decimals below a thousand and the carry into one, the full amount where
/// the locale writes no compact numbers, and the full amount where an
/// app's own letter has no room beside a long money affix.
#[test]
fn compact_money() {
    let en = locale("en_US");
    let usd = |raw, scale| text(Fmt::compact_money(fx(raw, scale), USD), &en);
    let cases = [
        (0, 2, "$0.00"),
        (9_995, 1, "$999.50"),
        // 999.996 is $1,000.00 at the currency's decimals: it carries.
        (999_996, 3, "$1K"),
        (123_456, 0, "$123K"),
        (1_234_567, 0, "$1.2M"),
        (-150_000_000, 2, "-$1.5M"),
        (2_000_000_000, 0, "$2B"),
    ];
    for (raw, scale, want) in cases {
        assert_eq!(usd(raw, scale), want, "{raw} at {scale}");
    }
    let million = Fmt::compact_money(fx(-150_000_000, 2), USD);
    assert_eq!(text(million.accounting(), &en), "($1.5M)");
    assert_eq!(text(million.decimals(2, 2), &en), "-$1.50M");
    assert_eq!(
        text(million.currency_display(CurrencyDisplay::Code), &en),
        "-USD\u{a0}1.5M"
    );
    assert_eq!(
        text(million.currency_display(CurrencyDisplay::Hidden), &en),
        "-1.5M"
    );
    // The currency's own decimals: none for the yen.
    assert_eq!(text(Fmt::compact_money(fx(999, 0), JPY), &en), "¥999");
    assert_eq!(
        text(Fmt::compact_money(fx(1_234_567, 0), JPY), &en),
        "¥1.2M"
    );
    // en_CA's own dollar, compact; de_DE writes no compact numbers.
    let ca = Locale::from_raw(&RawFacts {
        region: "CA".to_owned(),
        ..fixture("en_US").raw
    })
    .0;
    let one = text(Fmt::money(fx(1, 0), CAD), &ca);
    let symbol = one.strip_suffix("1.00").expect("a prefix currency");
    assert_eq!(
        text(Fmt::compact_money(fx(1_234_567, 0), CAD), &ca),
        format!("{symbol}1.2M")
    );
    let de = locale("de_DE");
    let amount = fx(123_456_789, 2);
    assert_eq!(
        text(Fmt::compact_money(amount, EUR), &de),
        "1.234.567,89\u{a0}€"
    );
    assert_eq!(
        text(Fmt::compact_money(amount, EUR), &de),
        text(Fmt::money(amount, EUR), &de)
    );
    // A carry below zero, and in the accounting style.
    let carried = Fmt::compact_money(fx(-999_996, 3), USD);
    assert_eq!(text(carried, &en), "-$1K");
    assert_eq!(text(carried.accounting(), &en), "($1K)");
    // The rounding decides the carry: down stays under a thousand, up
    // reaches it; the yen carries at no decimals.
    let edge = |raw, round| text(Fmt::compact_money(fx(raw, 3), USD).round(round), &en);
    assert_eq!(edge(999_999, Round::Down), "$999.99");
    assert_eq!(edge(999_991, Round::Up), "$1K");
    assert_eq!(text(Fmt::compact_money(fx(9_996, 1), JPY), &en), "¥1K");
    // A rounded zero is not negative: a plus with Sign::Always.
    let zero = Fmt::compact_money(fx(-1, 3), USD).sign(Sign::Always);
    assert_eq!(text(zero, &en), "+$0.00");
    // Room is decided once for the locale. A money suffix that holds the
    // currency and `text` bytes of its own beside the region's letters:
    // with 19 there is no room for a letter and an ISO code (1 + 19 + 5 >
    // 24), so every amount is written in full; with 18 there is.
    let suffixed = |text: &str| {
        let mut raw = fixture("en_US").raw;
        let currency = &mut raw.styles[NumberStyle::Currency as usize];
        currency.positive_prefix = String::new();
        currency.positive_suffix = format!("¤{text}");
        let (locale, fallbacks) = Locale::from_raw(&raw);
        assert!(fallbacks.is_empty(), "{fallbacks:?}");
        locale
    };
    let tight = suffixed(" abcdefghijklmnopqr");
    assert!(tight.compact_suffixes().is_some());
    assert_eq!(tight.compact_money_suffixes(), None);
    for raw in [999, 1_234_567] {
        let amount = fx(raw, 0);
        assert_eq!(
            text(Fmt::compact_money(amount, USD), &tight),
            text(Fmt::money(amount, USD), &tight)
        );
        assert_eq!(
            text(
                Fmt::compact_money(amount, USD).currency_display(CurrencyDisplay::Code),
                &tight
            ),
            text(
                Fmt::money(amount, USD).currency_display(CurrencyDisplay::Code),
                &tight
            )
        );
    }
    assert_eq!(
        text(Fmt::money(fx(1_234_567, 0), USD), &tight),
        "1,234,567.00$ abcdefghijklmnopqr"
    );
    let roomy = suffixed(" abcdefghijklmnopq");
    assert_eq!(roomy.compact_money_suffixes(), Some(["K", "M", "B", "T"]));
    assert_eq!(
        text(Fmt::compact_money(fx(1_234_567, 0), USD), &roomy),
        "1.2M$ abcdefghijklmnopq"
    );
    // The code takes the symbol's place after the letter, with the U+00A0
    // a code keeps on its side toward the amount: the letter, the U+00A0,
    // the code and the text fill the suffix's 24 bytes.
    assert_eq!(
        text(
            Fmt::compact_money(fx(1_234_567, 0), USD).currency_display(CurrencyDisplay::Code),
            &roomy
        ),
        "1.2M\u{a0}USD abcdefghijklmnopq"
    );
    // An app's own five-byte letters need room for five.
    let (long, _) = kui_locale::LocaleBuilder::from_raw(fixture("en_US").raw)
        .compact(Some(["thou", "milli", "billi", "trill"]))
        .build();
    assert_eq!(long.compact_money_suffixes(), long.compact_suffixes());
    assert_eq!(
        text(Fmt::compact_money(fx(1_234_567, 0), USD), &long),
        "$1.2milli"
    );
}

/// Digit systems: ar_EG's Arabic-Indic digits and marks (in its goldens
/// too), a builder's Devanagari, and the fallbacks the derivation names.
#[test]
fn digit_systems_and_fallbacks() {
    let ar = locale("ar_EG");
    let figure = Fmt::number(fx(-12_345, 1)).figure(&ar);
    assert_eq!(figure.body(), b"1,234.5", "the body holds codes");
    assert_eq!(figure.digits().zero(), '\u{660}');
    assert!(figure.digits().arabic_marks());
    assert_eq!(figure.to_string(), "\u{61c}-١٬٢٣٤٫٥");

    let deva = Locale::builder().digits('\u{966}').build();
    assert_eq!(deva.1, Fallbacks::NONE);
    assert_eq!(text(Fmt::number(fx(12_345, 1)), &deva.0), "१,२३४.५");

    // Not ten consecutive digits: ASCII. Range samples written in the OS's
    // own digits are dropped too, reported as `RANGES` when present.
    let mut raw = fixture("ar_EG").raw;
    raw.digits[7] = "x".to_owned();
    let (broken, fallbacks) = Locale::from_raw(&raw);
    assert_eq!(fallbacks, Fallbacks::DIGITS | Fallbacks::RANGES);
    assert_eq!(text(Fmt::number(fx(12_345, 1)), &broken), "1٬234٫5");
    assert_eq!(broken.digits(), DigitSystem::LATIN.with_arabic_marks());
    raw.ranges.clear();
    assert_eq!(Locale::from_raw(&raw).1, Fallbacks::DIGITS);

    // A mark no body holds.
    let (dot, fallbacks) = Locale::builder().marks('\u{b7}', ',').build();
    assert_eq!(fallbacks, Fallbacks::MARKS);
    assert_eq!((dot.decimal(), dot.grouping()), ('.', ','));
    assert_eq!(text(Fmt::number(fx(12_345, 1)), &dot), "1,234.5");
    let (same, fallbacks) = Locale::builder().marks(',', ',').build();
    assert_eq!((fallbacks, same.decimal()), (Fallbacks::MARKS, '.'));

    // A money style without its slot: the decimal style with the ISO code
    // in front; accounting keeps its own.
    let mut raw = fixture("en_US").raw;
    raw.styles[NumberStyle::Currency as usize].positive_prefix = String::new();
    let (slotless, fallbacks) = Locale::from_raw(&raw);
    assert_eq!(fallbacks, Fallbacks::CURRENCY);
    let v = fx(-12_345, 1);
    // The sign first, as `ascii` and en_US write it.
    assert_eq!(text(Fmt::money(v, EUR), &slotless), "-EUR\u{a0}1,234.50");
    assert_eq!(
        text(
            Fmt::money(v, EUR).sign(Sign::Always).decimals(0, 0),
            &slotless
        ),
        "-EUR\u{a0}1,234"
    );
    assert_eq!(
        text(Fmt::money(fx(12_345, 1), EUR).sign(Sign::Always), &slotless),
        "+EUR\u{a0}1,234.50"
    );

    // A sign too long for a fallback affix is the ASCII sign: a negative
    // number never loses its minus.
    let mut raw = fixture("en_US").raw;
    raw.minus = "\u{2212}".repeat(9);
    raw.styles[NumberStyle::Decimal as usize].negative_prefix = "\u{2212}".repeat(9);
    let (long_minus, fallbacks) = Locale::from_raw(&raw);
    assert!(fallbacks.contains(Fallbacks::DECIMAL), "{fallbacks:?}");
    assert_eq!(text(Fmt::number(fx(-5, 0)), &long_minus), "-5");
    assert_eq!(
        text(Fmt::money(v, EUR).accounting(), &slotless),
        "(€1,234.50)"
    );

    // Forced by the host's self-check.
    let en = fixture("en_US").raw;
    let (forced, taken) = Locale::from_raw_with(&en, Fallbacks::ACCOUNTING | Fallbacks::PERCENT);
    assert_eq!(taken, Fallbacks::ACCOUNTING | Fallbacks::PERCENT);
    assert_eq!(text(Fmt::money(v, USD).accounting(), &forced), "-$1,234.50");
    assert_eq!(text(Fmt::percent(fx(-125, 3)), &forced), "-12.5%");
    // A locale has one digit system: the decimal fallback's ASCII digits
    // are every style's, reported as the digits' fallback too (and range
    // samples written in the OS's own digits are dropped).
    let (forced, taken) = Locale::from_raw_with(&fixture("ar_EG").raw, Fallbacks::DECIMAL);
    assert_eq!(
        taken,
        Fallbacks::DECIMAL | Fallbacks::DIGITS | Fallbacks::RANGES
    );
    assert_eq!(
        text(Fmt::number(fx(-12_345, 1)), &forced),
        "\u{61c}-1٬234٫5"
    );
    let own = text(Fmt::money(fx(-12_345, 1), EUR), &locale("ar_EG"));
    let ascii_digits: String = own
        .chars()
        .map(|c| match c {
            '\u{660}'..='\u{669}' => char::from(b'0' + (u32::from(c) - 0x660) as u8),
            _ => c,
        })
        .collect();
    assert_eq!(text(Fmt::money(fx(-12_345, 1), EUR), &forced), ascii_digits);
    assert_eq!(
        text(Fmt::percent(fx(125, 3)), &forced),
        text(Fmt::percent(fx(125, 3)), &locale("ar_EG"))
            .replace('\u{661}', "1")
            .replace('\u{662}', "2")
            .replace('\u{665}', "5")
    );
    let (_, taken) = Locale::from_raw_with(&en, Fallbacks::DECIMAL);
    assert_eq!(taken, Fallbacks::DECIMAL, "ASCII digits already");
    let (forced, _) = Locale::from_raw_with(&fixture("en_IN").raw, Fallbacks::DECIMAL);
    assert_eq!(text(Fmt::number(fx(1_234_567, 0)), &forced), "1,234,567");
    let names: Vec<&str> = (Fallbacks::DIGITS | Fallbacks::CURRENCY).names().collect();
    assert_eq!(names, ["digits", "currency"]);
}

/// One mark pair a body cannot hold borrows the other's; the currency and
/// percent fallbacks keep the decimal style's grouping; affixes that would
/// drop a minus take the fallback.
#[test]
fn mark_pairs_and_style_fallbacks() {
    // One pair a body cannot hold takes the other's marks: pt_CV, kea_CV
    // and en_CV report `$` as money's decimal mark.
    let (cv, fallbacks) = Locale::builder()
        .marks(',', '\u{a0}')
        .money_marks('$', '\u{a0}')
        .build();
    assert_eq!(fallbacks, Fallbacks::MARKS);
    assert_eq!(text(Fmt::number(fx(12_345, 1)), &cv), "1\u{a0}234,5");
    assert_eq!(
        text(Fmt::money(fx(12_345, 1), USD), &cv),
        "USD 1\u{a0}234,50"
    );
    let (money_only, fallbacks) = Locale::builder()
        .marks('$', '\u{a0}')
        .money_marks(',', '.')
        .build();
    assert_eq!(fallbacks, Fallbacks::MARKS);
    assert_eq!(text(Fmt::number(fx(12_345, 1)), &money_only), "1.234,5");
    let (neither, fallbacks) = Locale::builder()
        .marks('$', ' ')
        .money_marks('\u{b7}', ' ')
        .build();
    assert_eq!(fallbacks, Fallbacks::MARKS);
    assert_eq!(
        text(Fmt::money(fx(12_345, 1), USD), &neither),
        "USD 1,234.50"
    );
    // An Arabic pair lends its marks too, swapped in as before.
    let mut raw = fixture("ar_EG").raw;
    raw.currency_decimal = "$".to_owned();
    let (ar_money, fallbacks) = Locale::from_raw(&raw);
    assert_eq!(fallbacks, Fallbacks::MARKS);
    assert!(ar_money.digits().arabic_marks());
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), EUR), &ar_money),
        text(Fmt::money(fx(-12_345, 1), EUR), &locale("ar_EG"))
    );
    // A literal `.` and `,` beside an Arabic pair would be swapped too: that
    // pair takes the Arabic pair's marks.
    let mut raw = fixture("ar_EG").raw;
    raw.currency_decimal = ".".to_owned();
    raw.currency_grouping = ",".to_owned();
    let (ar_ascii, fallbacks) = Locale::from_raw(&raw);
    assert_eq!(fallbacks, Fallbacks::MARKS);
    assert!(ar_ascii.digits().arabic_marks());
    assert_eq!(
        text(Fmt::money(fx(-1_234_567, 1), EUR), &ar_ascii),
        text(Fmt::money(fx(-1_234_567, 1), EUR), &locale("ar_EG"))
    );
    // The currency and percent fallbacks keep the decimal style's grouping.
    let (forced, taken) = Locale::from_raw_with(&fixture("en_IN").raw, Fallbacks::CURRENCY);
    assert_eq!(taken, Fallbacks::CURRENCY);
    assert_eq!(
        text(Fmt::money(fx(123_456_700, 2), INR), &forced),
        "INR\u{a0}12,34,567.00"
    );
    let (forced, _) = Locale::from_raw_with(&fixture("en_IN").raw, Fallbacks::PERCENT);
    assert_eq!(text(Fmt::percent(fx(1_234_567, 2)), &forced), "12,34,567%");
    // When the decimal style fell back too, money groups as numbers do.
    let (forced, taken) = Locale::from_raw_with(
        &fixture("en_IN").raw,
        Fallbacks::DECIMAL | Fallbacks::CURRENCY,
    );
    assert_eq!(taken, Fallbacks::DECIMAL | Fallbacks::CURRENCY);
    assert_eq!(text(Fmt::number(fx(1_234_567, 0)), &forced), "1,234,567");
    assert_eq!(
        text(Fmt::money(fx(123_456_700, 2), INR), &forced),
        "INR\u{a0}1,234,567.00"
    );
    // Negative affixes that are the positive ones: the fallback's minus.
    let (bare, taken) = Locale::from_raw(&RawFacts::default());
    assert!(
        taken.contains(Fallbacks::DECIMAL | Fallbacks::PERCENT),
        "{taken:?}"
    );
    assert_eq!(text(Fmt::number(fx(-5, 0)), &bare), "-5");
    assert_eq!(text(Fmt::percent(fx(-125, 3)), &bare), "-12.5%");
}

/// The builder's signs reach the affixes, its marks take back what
/// `grouping` reports, and a currency's decimals are clamped once.
#[test]
fn builder_signs_marks_and_decimals() {
    // The signs reach the affixes: a new minus is written, and the plus
    // takes its place.
    let de = kui_locale::LocaleBuilder::from_raw(fixture("de_DE").raw)
        .signs("\u{2212}", "+")
        .build()
        .0;
    assert_eq!(text(Fmt::number(fx(-5, 0)), &de), "\u{2212}5");
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), EUR), &de),
        "\u{2212}1.234,50\u{a0}€"
    );
    assert_eq!(
        text(Fmt::money(fx(12_345, 1), EUR).sign(Sign::Always), &de),
        "+1.234,50\u{a0}€"
    );
    // A minus of two characters (ar_EG's U+061C and `-`) is replaced whole;
    // the percent suffix's lone U+061C stays.
    let ar = locale("ar_EG");
    let ar_signs = kui_locale::LocaleBuilder::from_raw(fixture("ar_EG").raw)
        .signs("\u{2212}", "+")
        .build()
        .0;
    for fmt in [
        Fmt::number(fx(-5, 0)),
        Fmt::money(fx(-12_345, 1), EUR),
        Fmt::percent(fx(-125, 3)),
    ] {
        let own = text(fmt, &ar);
        assert!(own.contains("\u{61c}-"), "{own:?}");
        assert_eq!(
            text(fmt, &ar_signs),
            own.replacen("\u{61c}-", "\u{2212}", 1)
        );
    }
    assert!(text(Fmt::percent(fx(-125, 3)), &ar_signs).ends_with("\u{61c}"));
    // U+0000, as `grouping` reports it, groups nothing.
    let (plain, fallbacks) = Locale::builder().marks(',', '\0').build();
    assert_eq!(fallbacks, Fallbacks::NONE);
    assert_eq!((plain.decimal(), plain.grouping()), (',', '\0'));
    assert_eq!(text(Fmt::number(fx(1_234_567, 1)), &plain), "123456,7");
    let again = Locale::builder()
        .marks(plain.decimal(), plain.grouping())
        .build()
        .0;
    assert!(again.same_facts(&plain));
    // A currency's decimals, clamped once where the table is made.
    let wide = Locale::builder()
        .add_currency(CAD, "$", 20, [false, false])
        .build()
        .0;
    assert_eq!(wide.currency_digits(CAD), 18);
    assert_eq!(wide.currency_info(CAD).map(|c| c.digits), Some(18));
}

/// `ascii`, the builder, the currency table and equality.
#[test]
fn locales_and_their_facts() {
    let ascii = Locale::ascii();
    assert!(Arc::ptr_eq(&ascii, &Locale::ascii()), "made once");
    assert_eq!(text(Fmt::number(fx(-12_345, 1)), &ascii), "-1,234.5");
    assert_eq!(text(Fmt::percent(fx(125, 3)), &ascii), "12.5%");
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), USD), &ascii),
        "-USD 1,234.50"
    );
    assert_eq!(ascii.currency(), Currency::NONE);
    assert_eq!(ascii.currencies().len(), 0);

    let swiss = Locale::builder()
        .id("x_CH", "x", "CH")
        .marks('.', '\u{2019}')
        .money_marks('.', '\u{2019}')
        .affixes(NumberStyle::Currency, ["¤", ""], ["¤-", ""])
        .add_currency(CHF, "Fr.", 2, [false, false])
        .currency(CHF)
        .build();
    assert_eq!(swiss.1, Fallbacks::NONE);
    let swiss = swiss.0;
    assert_eq!(
        (swiss.id(), swiss.language(), swiss.region()),
        ("x_CH", "x", "CH")
    );
    assert_eq!(
        text(Fmt::number(fx(1_234_567, 0)), &swiss),
        "1\u{2019}234\u{2019}567"
    );
    assert_eq!(
        text(Fmt::money(fx(12_345, 1), CHF), &swiss),
        "Fr.\u{a0}1\u{2019}234.50"
    );
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), CHF), &swiss),
        "Fr.-1\u{2019}234.50"
    );
    assert_eq!(swiss.currency(), CHF);

    // A symbol too long for the affix: the ISO code in its place, spaced
    // as letters are, and the figure equals the one the code makes.
    let long = Locale::builder()
        .affixes(NumberStyle::Currency, ["¤", ""], ["-¤", ""])
        .add_currency(CAD, &"$".repeat(23), 2, [false, false])
        .build()
        .0;
    let by_symbol = Fmt::money(fx(1, 0), CAD).figure(&long);
    assert_eq!(by_symbol.to_string(), "CAD\u{a0}1.00");
    assert_eq!(
        by_symbol,
        Fmt::money(fx(1, 0), CAD)
            .currency_display(CurrencyDisplay::Code)
            .figure(&long)
    );
    let hash = |f: &Figure| {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        BuildHasherDefault::<DefaultHasher>::default().hash_one(f)
    };
    assert_eq!(
        hash(&by_symbol),
        hash(
            &Fmt::money(fx(1, 0), CAD)
                .currency_display(CurrencyDisplay::Code)
                .figure(&long)
        )
    );

    // The default decimals of a code a locale does not list: the common
    // currencies' own, the same in every fixture.
    for id in FIXTURE_IDS {
        for c in fixture(id).raw.currencies.iter().filter(|c| c.common) {
            let code = Currency::parse(&c.code).unwrap();
            assert_eq!(code.default_digits(), c.digits, "{id}: {}", c.code);
        }
    }

    let en = locale("en_US");
    let info = en.currency_info(CAD).unwrap();
    assert_eq!(
        (
            info.symbol,
            info.name,
            info.digits,
            info.common,
            info.symbol_edges
        ),
        ("CA$", "Canadian Dollar", 2, true, [false, true])
    );
    assert_eq!(en.currency_info(Currency::code(*b"ZZZ")), None);
    assert_eq!(en.currencies().len(), fixture("en_US").raw.currencies.len());
    assert!(en.currencies().map(|c| c.code).is_sorted());
    assert_eq!(
        (en.decimal(), en.grouping(), en.currency()),
        ('.', ',', USD)
    );

    // Equal by epoch; the same facts by value.
    let again = locale("en_US");
    assert_ne!(en, again);
    assert!(en.same_facts(&again));
    assert!(!en.same_facts(&locale("en_GB")));
    assert!(again.epoch() > en.epoch());
    assert_eq!(Currency::parse("eur"), None);
    assert_eq!(Currency::parse("EURO"), None);
    assert_eq!(Currency::parse("EUR"), Some(EUR));
    assert_eq!(EUR.to_string(), "EUR");
}

/// Raw facts an app makes whose text, currency names aside, passes the
/// 64 KB a locale holds give `ascii`'s locale, every style and date form
/// reported: a sign or a symbol is never left empty (a negative amount
/// written with no minus). Digits and marks other than ASCII's are
/// reported too.
#[test]
fn other_text_past_64_kb_gives_the_ascii_locale() {
    let mut raw = fixture("en_US").raw;
    raw.region = "x".repeat(65_535 - raw.id.len() - raw.language.len());
    let (full, taken) = Locale::from_raw(&raw);
    let every = Fallbacks::DECIMAL
        | Fallbacks::PERCENT
        | Fallbacks::CURRENCY
        | Fallbacks::ACCOUNTING
        | Fallbacks::DATES
        | Fallbacks::RANGES;
    assert_eq!(taken, every);
    assert!(full.same_facts(&Locale::ascii()));
    assert_eq!(text(Fmt::number(fx(-12_345, 1)), &full), "-1,234.5");
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), USD), &full),
        "-USD 1,234.50"
    );
    raw.digits = fixture("ar_EG").raw.digits;
    let (_, taken) = Locale::from_raw(&raw);
    assert_eq!(taken, every | Fallbacks::DIGITS);
    raw.digits = fixture("en_US").raw.digits;
    let de = fixture("de_DE").raw;
    raw.currency_decimal = de.currency_decimal;
    raw.currency_grouping = de.currency_grouping;
    let (german, taken) = Locale::from_raw(&raw);
    assert_eq!(taken, every | Fallbacks::MARKS);
    assert_eq!(text(Fmt::number(fx(-12_345, 1)), &german), "-1,234.5");
}

/// A span reaches the first 64 KB of a locale's text: the currency names
/// go in last, and those past it are left empty; every symbol, every other
/// name and the rest of the locale are whole.
#[test]
fn currency_names_past_64_kb_are_left_out() {
    let mut raw = fixture("en_US").raw;
    let letters = |i: usize| {
        [
            b'A' + (i / 26 / 26) as u8,
            b'A' + (i / 26 % 26) as u8,
            b'A' + (i % 26) as u8,
        ]
    };
    raw.currencies = (0..400)
        .map(|i| kui_locale::CurrencyFacts {
            code: String::from_utf8(letters(i).to_vec()).unwrap(),
            symbol: format!("s{i}"),
            name: format!("{i:0>200}"),
            digits: 2,
            common: true,
            symbol_edges: [false, false],
        })
        .collect();
    raw.currency = "AAA".to_owned();
    let (locale, taken) = Locale::from_raw(&raw);
    assert!(taken.is_empty(), "{taken:?}");
    let names: Vec<&str> = locale.currencies().map(|c| c.name).collect();
    let kept = names.iter().take_while(|n| !n.is_empty()).count();
    assert!((250..330).contains(&kept), "{kept} names kept");
    assert!(names[kept..].iter().all(|n| n.is_empty()));
    for (i, info) in locale.currencies().enumerate() {
        assert_eq!(info.code, Currency::code(letters(i)));
        assert_eq!(info.symbol, format!("s{i}"));
        if i < kept {
            assert_eq!(info.name, format!("{i:0>200}"));
        }
    }
    assert_eq!(
        text(Fmt::money(fx(-12_345, 1), Currency::code(*b"AAA")), &locale),
        "-s0\u{a0}1,234.50"
    );
    let at = kui_locale::CivilDateTime::new(
        kui_locale::CivilDate::new(2026, 1, 15).unwrap(),
        9,
        5,
        7,
        0,
    )
    .unwrap();
    assert_eq!(
        kui_locale::date(at, kui_locale::DateForm::Full, &locale).as_str(),
        "Thursday, January 15, 2026"
    );
}
