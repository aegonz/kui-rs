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
//!
//! - `locale/parse_de_money`: de_DE money typed back, four texts read in
//!   turn (`1.234,56 €`, a negative, a short one and one with the symbol
//!   first).
//! - `locale/check_partial_typing`: every prefix of a 12-character de_DE
//!   number (`1.234.567,89`) checked as it is typed: one iteration is all
//!   twelve.
//!
//! Each format row is one `Fmt::figure` from a locale derived from its
//! fixture, the value changing each call. Each prints one `[alloc-totals]` record over a
//! fixed sample after a warm-up, so its counts are exact; the gate holds
//! them at none. Wall time is advisory (ADR-001), reviewed against the
//! note's bars (40 ns and 60 ns; 150 ns for a parse, 1 µs for the twelve
//! prefixes).

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::testing::fixture;
use kui_locale::{
    Currency, Figure, Fixed, Fmt, Locale, NumberParse, Partial, check_partial, parse_number,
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
    let rows: [(&str, &str, Make); 5] = [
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
    let mut warm = [false; 2];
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
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = locale, parsing
);
criterion_main!(benches);
