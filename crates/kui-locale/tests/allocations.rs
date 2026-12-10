//! Test 12, the numbers' part (design note §9): formatting allocates
//! nothing. 100,000 figures (numbers, money, accounting, percentages,
//! compact values, in seven locales, with every option) and their UTF-8,
//! after the locales are made, count 0 allocations on this thread. And
//! §6.1's memory row: a locale's heap stays within 24 KB.

use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::testing::{FIXTURE_IDS, fixture};
use kui_locale::{Currency, Fixed, Fmt, Locale, Round, Sign, UTF8_MAX};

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
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;

    let start = Snapshot::now();
    for i in 0..100_000_usize {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let value = Fixed::new((seed >> 4) as i64 % 10_000_000_000_000, (seed % 5) as u8);
        let locale = locales.get(i % 8).unwrap_or(&ascii);
        let currency = codes[i % codes.len()];
        let fmt = match i % 6 {
            0 => Fmt::number(value).decimals(0, 3).sign(Sign::Always),
            1 => Fmt::money(value, currency),
            2 => Fmt::money(value, currency)
                .accounting()
                .round(Round::HalfUp),
            3 => Fmt::percent(value).code(),
            4 => Fmt::compact(value),
            _ => Fmt::money(value, currency)
                .code()
                .symbol(i % 2 == 0)
                .grouping(false),
        };
        let figure = std::hint::black_box(fmt.figure(locale));
        written += figure.write_utf8(&mut out).len();
    }
    let counts = Snapshot::now().since(start);
    assert!(written > 100_000, "every figure was written");
    assert_eq!(
        (counts.allocs(), counts.deallocs()),
        (0, 0),
        "100,000 figures and their UTF-8"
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
