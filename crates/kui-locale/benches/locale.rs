//! kui-locale's rows for `cargo perfcheck` (design note §6.1):
//!
//! - `locale/format_number`: en_US, a seven-digit number with two decimals
//!   (`1,234,567.89`), alternating with its negative.
//! - `locale/format_money_de`: de_DE euros (`-1.234,56 €`).
//! - `locale/format_money_en_accounting`: en_US accounting dollars
//!   (`($1,234.56)`).
//! - `locale/format_money_en_in`: en_IN rupees in lakhs
//!   (`₹12,34,567.00`).
//! - `locale/format_money_rounded`: en_US dollars held at four decimals
//!   and shown at two (`$1,234.5679`, `$1,234.57`): the rounding path.
//! - `locale/format_money_other`: en_US writing euros (`€1,234.56`), a
//!   currency other than the locale's own: its entry found by a search of
//!   the currency table, where the other rows take the own one directly.
//!
//! - `locale/parse_de_money`: de_DE money typed back, four texts read in
//!   turn (`1.234,56 €`, a negative, a short one and one with the symbol
//!   first).
//! - `locale/check_partial_typing`: every prefix of a 12-character de_DE
//!   number (`1.234.567,89`) checked as it is typed: one iteration is all
//!   twelve.
//! - `locale/check_partial_invalid`: a de_DE number with a stray letter
//!   typed last (`1.234,5x`), checked: what each key costs while a field
//!   shows its error. No bar of its own; it reads beside the typing row.
//!
//! - `locale/fold_contains_ascii`: a 6-character query, folded once, found
//!   at the end of a 64-character ASCII text.
//! - `locale/fold_contains_ascii_short`: the same query at the end of a
//!   16-character ASCII text, so a short text pays no more than before.
//! - `locale/fold_contains_ascii_none`: a 5-character query not in the
//!   64-character text, whose last word holds its first letter twice: the
//!   whole text read.
//! - `locale/fold_contains_latin`: the same in a 64-character French text
//!   with accents, the query written with them too (`Brûlée`).
//! - `locale/fold_cmp`: two 16-character Latin texts that fold alike but
//!   for their last character, compared folded.
//!
//! - `locale/format_date_numeric`: en_US's numeric date as a figure
//!   (`1/15/26`), the day changing each call.
//! - `locale/format_date_long`: de_DE's long date in words (`15. Januar
//!   2026`), the day changing each call.
//! - `locale/format_time`: en_US's time to the second as a figure
//!   (`9:05:07` + NNBSP + `AM`), the second changing each call.
//! - `locale/relative_day`: en_US's words for a day from today, the
//!   offset going round −35 to +35 (named days, numbers, and none).
//!
//! - `locale/parse_date_iso`: ISO 8601 read back under de_DE, four texts
//!   in turn (a date, a basic date, a date with a time and an offset, one
//!   with a fraction of a second).
//! - `locale/parse_date_de`: de_DE numeric dates (`9.12.2026`, a padded
//!   one, a two-digit year and one with spaces).
//! - `locale/parse_date_names`: de_DE dates with a month's name
//!   (`9. Dezember 2026`, the short name with its dot, a weekday's name and
//!   the standalone form).
//!
//! Each format row is one `Fmt::figure` from a locale derived from its
//! fixture, the value changing each call. Each prints one `[alloc-totals]` record over a
//! fixed sample after a warm-up, so its counts are exact; the gate holds
//! them at none. Wall time is advisory (ADR-001), reviewed against the
//! note's bars (40 ns and 60 ns; 150 ns for a parse, 1 µs for the twelve
//! prefixes; 80 ns and 200 ns for a search, 100 ns for a comparison; 60
//! ns and 120 ns for the dates, 50 ns for the time, 30 ns for relative
//! days; 200 ns for each date parse).

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::fold::{self, Needle};
use kui_locale::testing::fixture;
use kui_locale::{
    CivilDate, CivilDateTime, Currency, DateForm, DateParse, Figure, Fixed, Fmt, Locale,
    NumberParse, Partial, check_partial, date, date_figure, parse_date, parse_number, relative_day,
};
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Figures before the allocation sample.
const WARMUP: u64 = 4_096;
/// Figures in the allocation sample.
const SAMPLE: u64 = 65_536;

/// The description of a row's `n`th figure.
type Make = fn(i64) -> Fmt;

/// One row: a locale and the figure it writes for the `n`th value.
struct Row {
    locale: Locale,
    make: Make,
    n: i64,
}

impl Row {
    fn new(id: &str, make: Make) -> Self {
        Self {
            locale: Locale::from_raw(&fixture(id).raw).0,
            make,
            n: 0,
        }
    }

    #[inline]
    fn next(&mut self) -> Figure {
        self.n = (self.n + 1) & 0xff;
        let fmt = (self.make)(black_box(self.n));
        fmt.figure(&self.locale)
    }

    /// The counts of [`SAMPLE`] figures after [`WARMUP`].
    fn sample(&mut self) -> AllocTotals {
        for _ in 0..WARMUP {
            black_box(self.next());
        }
        let start = Snapshot::now();
        for _ in 0..SAMPLE {
            black_box(self.next());
        }
        let counts = Snapshot::now().since(start).region(0);
        AllocTotals {
            iters: SAMPLE,
            allocs: counts.allocs,
            deallocs: counts.deallocs,
            alloc_bytes: counts.alloc_bytes,
            dealloc_bytes: counts.dealloc_bytes,
        }
    }
}

const EUR: Currency = Currency::code(*b"EUR");
const USD: Currency = Currency::code(*b"USD");
const INR: Currency = Currency::code(*b"INR");

/// The `n`th value: 1,234,567.89 give or take, its sign alternating.
const fn value(n: i64, base: i64) -> Fixed {
    let raw = base + n;
    Fixed::new(if n & 1 == 0 { raw } else { -raw }, 2)
}

fn locale(c: &mut Criterion) {
    let mut group = c.benchmark_group("locale");
    let rows: [(&str, &str, Make); 6] = [
        ("format_number", "en_US", |n| {
            Fmt::number(value(n, 123_456_789))
        }),
        ("format_money_de", "de_DE", |n| {
            Fmt::money(value(n, 123_456), EUR)
        }),
        ("format_money_en_accounting", "en_US", |n| {
            Fmt::money(value(n, 123_456), USD).accounting()
        }),
        ("format_money_en_in", "en_IN", |n| {
            Fmt::money(value(n, 123_456_700), INR)
        }),
        ("format_money_rounded", "en_US", |n| {
            let v = value(n, 12_345_679);
            Fmt::money(Fixed::new(v.raw, 4), USD)
        }),
        ("format_money_other", "en_US", |n| {
            Fmt::money(value(n, 123_456), EUR)
        }),
    ];
    for (name, id, make) in rows {
        // Made on the first call: listing the rows builds nothing.
        let mut row: Option<Row> = None;
        group.bench_function(name, move |b| {
            let row = row.get_or_insert_with(|| {
                let mut row = Row::new(id, make);
                let totals = row.sample();
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&format!("locale/{name}"), &totals)
                );
                row
            });
            b.iter(|| black_box(row.next()));
        });
    }
    group.finish();
}

/// The texts a parse row reads, one per call in turn.
const DE_MONEY: [&str; 4] = ["1.234,56 €", "-9.876,54 €", "12,30 €", "€ 1.000.000,00"];
const TYPING: &str = "1.234.567,89";
const INVALID: &str = "1.234,5x";

/// The allocation record of `SAMPLE` calls of `f` after `WARMUP`.
fn sample(name: &str, mut f: impl FnMut(usize)) {
    for i in 0..WARMUP as usize {
        f(i);
    }
    let start = Snapshot::now();
    for i in 0..SAMPLE as usize {
        f(i);
    }
    let counts = Snapshot::now().since(start).region(0);
    let totals = AllocTotals {
        iters: SAMPLE,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    };
    eprintln!(
        "{}",
        kui_perf_schema::format_alloc_totals_line(&format!("locale/{name}"), &totals)
    );
}

fn parsing(c: &mut Criterion) {
    let mut group = c.benchmark_group("locale");
    let de = Locale::from_raw(&fixture("de_DE").raw).0;
    let money = NumberParse::typed().money(EUR);
    let parse = |i: usize| {
        let text = DE_MONEY[i & 3];
        black_box(parse_number(black_box(text), &de, money))
    };
    let ends: Vec<usize> = TYPING
        .char_indices()
        .map(|(at, c)| at + c.len_utf8())
        .collect();
    let typing = |_: usize| {
        let mut incomplete = 0;
        for &end in &ends {
            let partial = check_partial(black_box(&TYPING[..end]), &de, NumberParse::typed());
            incomplete += usize::from(partial == Partial::Incomplete);
        }
        black_box(incomplete)
    };
    let invalid =
        |_: usize| black_box(check_partial(black_box(INVALID), &de, NumberParse::typed()));
    assert_eq!(invalid(0), Partial::Invalid { at: 7 });
    let mut warm = [false; 3];
    group.bench_function("parse_de_money", |b| {
        if !std::mem::replace(&mut warm[0], true) {
            sample("parse_de_money", |i| {
                let _ = parse(i);
            });
        }
        let mut i = 0;
        b.iter(|| {
            i += 1;
            parse(i)
        });
    });
    group.bench_function("check_partial_typing", |b| {
        if !std::mem::replace(&mut warm[1], true) {
            sample("check_partial_typing", |i| {
                typing(i);
            });
        }
        b.iter(|| typing(0));
    });
    group.bench_function("check_partial_invalid", |b| {
        if !std::mem::replace(&mut warm[2], true) {
            sample("check_partial_invalid", |i| {
                invalid(i);
            });
        }
        b.iter(|| invalid(0));
    });
    group.finish();
}

/// The search rows' texts: 64 characters each, the query at the end (the
/// short row's text: 16 characters; the missing query: in no text).
const ASCII_TEXT: &str = "Fresh bread, cheese and olives from the market by the old window";
const ASCII_QUERY: &str = "WINDOW";
const SHORT_TEXT: &str = "Close the window";
const MISSING_QUERY: &str = "WAGON";
const LATIN_TEXT: &str = "Au menu ce soir: café noir, tarte aux pêches et une crème brûlée";
const LATIN_QUERY: &str = "Brûlée";
/// The comparison row's texts: 16 characters each.
const CMP: [&str; 2] = ["Crème brûlée n°1", "CRÈME BRÛLÉE N°2"];

fn folding(c: &mut Criterion) {
    for (text, query) in [(ASCII_TEXT, ASCII_QUERY), (LATIN_TEXT, LATIN_QUERY)] {
        assert_eq!((text.chars().count(), query.chars().count()), (64, 6));
    }
    assert!(CMP.iter().all(|t| t.chars().count() == 16));
    assert_eq!(SHORT_TEXT.len(), 16);
    let mut group = c.benchmark_group("locale");
    for (name, text, query, found) in [
        ("fold_contains_ascii", ASCII_TEXT, ASCII_QUERY, true),
        ("fold_contains_ascii_short", SHORT_TEXT, ASCII_QUERY, true),
        ("fold_contains_ascii_none", ASCII_TEXT, MISSING_QUERY, false),
        ("fold_contains_latin", LATIN_TEXT, LATIN_QUERY, true),
    ] {
        let needle = Needle::new(query).expect("a short query");
        assert_eq!(needle.found_in(text), found, "{name}");
        let mut warm = false;
        group.bench_function(name, |b| {
            if !std::mem::replace(&mut warm, true) {
                sample(name, |_| {
                    black_box(needle.found_in(black_box(text)));
                });
            }
            b.iter(|| needle.found_in(black_box(text)));
        });
    }
    assert!(fold::cmp(CMP[0], CMP[1]).is_lt());
    let mut warm = false;
    group.bench_function("fold_cmp", |b| {
        if !std::mem::replace(&mut warm, true) {
            sample("fold_cmp", |_| {
                black_box(fold::cmp(black_box(CMP[0]), black_box(CMP[1])));
            });
        }
        b.iter(|| fold::cmp(black_box(CMP[0]), black_box(CMP[1])));
    });
    group.finish();
}

/// 2026-01-15 09:05:07 local, as nanoseconds from 1970.
const MORNING_NS: i64 = 1_768_467_907_000_000_000;
const NS_PER_DAY: i64 = 86_400_000_000_000;

fn dates(c: &mut Criterion) {
    let mut group = c.benchmark_group("locale");
    let en = Locale::from_raw(&fixture("en_US").raw).0;
    let de = Locale::from_raw(&fixture("de_DE").raw).0;
    let at = |ns: i64| CivilDateTime::from_local_ns(MORNING_NS + ns);
    assert_eq!(
        date_figure(at(0), DateForm::Numeric, &en).map(|f| f.to_string()),
        Some("1/15/26".to_owned())
    );
    assert_eq!(date(at(0), DateForm::Long, &de).as_str(), "15. Januar 2026");
    let numeric = |i: usize| {
        black_box(date_figure(
            black_box(at(i as i64 % 400 * NS_PER_DAY)),
            DateForm::Numeric,
            &en,
        ))
    };
    let long = |i: usize| {
        black_box(date(
            black_box(at(i as i64 % 400 * NS_PER_DAY)),
            DateForm::Long,
            &de,
        ))
    };
    let time = |i: usize| {
        black_box(date_figure(
            black_box(at(i as i64 % 86_400 * 1_000_000_000)),
            DateForm::TimeSeconds,
            &en,
        ))
    };
    let today = at(0).date();
    let relative = |i: usize| {
        let day = CivilDate::from_days(today.days() + i as i64 % 71 - 35).unwrap_or(today);
        black_box(relative_day(black_box(day), today, &en))
    };
    let rows: [(&str, &dyn Fn(usize)); 4] = [
        ("format_date_numeric", &|i| {
            numeric(i);
        }),
        ("format_date_long", &|i| {
            long(i);
        }),
        ("format_time", &|i| {
            time(i);
        }),
        ("relative_day", &|i| {
            relative(i);
        }),
    ];
    for (name, row) in rows {
        let mut warm = false;
        group.bench_function(name, |b| {
            if !std::mem::replace(&mut warm, true) {
                sample(name, row);
            }
            let mut i = 0;
            b.iter(|| {
                i += 1;
                row(i);
            });
        });
    }
    group.finish();
}

/// The texts the date parse rows read, one per call in turn.
const DATES_ISO: [&str; 4] = [
    "2026-12-09",
    "20261209",
    "2026-12-09T14:30+01:00",
    "2026-12-09T14:30:05.250Z",
];
const DATES_DE: [&str; 4] = ["9.12.2026", "09.12.2026", "9.12.26", "9. 12. 2026"];
const DATES_NAMES: [&str; 4] = [
    "9. Dezember 2026",
    "9. Dez. 2026",
    "Mittwoch, 9. Dezember 2026",
    "9 dezember 2026",
];

fn date_parsing(c: &mut Criterion) {
    let mut group = c.benchmark_group("locale");
    let de = Locale::from_raw(&fixture("de_DE").raw).0;
    let opts = DateParse::new(CivilDate::new(2026, 12, 17).unwrap_or(CivilDate::EPOCH));
    let ninth = CivilDate::new(2026, 12, 9);
    for texts in [DATES_ISO, DATES_DE, DATES_NAMES] {
        for text in texts {
            let read = parse_date(text, &de, opts).map(|p| p.at.date()).ok();
            assert_eq!(read, ninth, "{text}");
        }
    }
    let rows: [(&str, [&str; 4]); 3] = [
        ("parse_date_iso", DATES_ISO),
        ("parse_date_de", DATES_DE),
        ("parse_date_names", DATES_NAMES),
    ];
    for (name, texts) in rows {
        let row = |i: usize| {
            black_box(parse_date(black_box(texts[i & 3]), &de, opts)).ok();
        };
        let mut warm = false;
        group.bench_function(name, |b| {
            if !std::mem::replace(&mut warm, true) {
                sample(name, row);
            }
            let mut i = 0;
            b.iter(|| {
                i += 1;
                row(i);
            });
        });
    }
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = locale, parsing, folding, dates, date_parsing
);
criterion_main!(benches);
