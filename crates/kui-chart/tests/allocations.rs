//! The chart's per-frame and per-update work allocates nothing: value and
//! date ticks, their labels, and `Cats` and `Slices` writes within the
//! capacity reserved for them. The control grows past it and allocates.

use kui_chart::labels::{self, Unit};
use kui_chart::locale::{CivilDate, Currency, Fixed, Locale, Weekday};
use kui_chart::ticks::{LevelWidths, dates, nice, target_for};
use kui_chart::{CatLabel, Cats, Month, Slices};
use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::testing::fixture;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// The allocations `f` makes on this thread.
fn allocs(f: impl FnOnce()) -> u64 {
    let start = Snapshot::now();
    f();
    Snapshot::now().since(start).allocs()
}

const WIDTHS: LevelWidths = LevelWidths {
    month_day: 45.0,
    medium: 90.0,
    year_month: 60.0,
    year: 32.0,
};

#[test]
fn ticks_labels_and_writes_allocate_nothing() {
    assert!(
        allocs(|| drop(std::hint::black_box(Box::new(1_u64)))) > 0,
        "control: the allocator counts"
    );
    let us = Locale::from_raw(&fixture("en_US").raw).0;
    let usd = Currency::code(*b"USD");
    let cats: Vec<CatLabel> = (1..=12)
        .map(|m| CatLabel::Month(Month::new(2026, m).unwrap()))
        .collect();
    let stacks = [CatLabel::text("North"), CatLabel::text("South")];
    let minor: Vec<i64> = (0..24).map(|i| i * 1_234).collect();
    let names = [CatLabel::text("East"), CatLabel::text("West")];
    let mut by_month = Cats::with_capacity(12, 2);
    let mut split = Slices::with_capacity(2);

    let n = allocs(|| {
        for lo in [-50_000, 0, 7] {
            let t = nice(
                Fixed::new(lo, 2),
                Fixed::new(123_456, 2),
                target_for(300.0),
                true,
            );
            for unit in [Unit::Number, Unit::Money(usd), Unit::Percent, Unit::Compact] {
                for v in t.iter() {
                    std::hint::black_box(labels::value(v, &t, unit, &us));
                }
            }
        }
        let from = CivilDate::new(2025, 12, 1).unwrap();
        for days in [30, 400, 4_000] {
            let to = CivilDate::from_days(from.days() + days).unwrap();
            let t = dates(from, to, 1_000.0 / days as f64, &WIDTHS, Weekday::Sunday);
            for i in 0..usize::from(t.count) {
                std::hint::black_box(labels::date_tick(&t, i, &us));
            }
        }
        for label in cats.iter().chain(&names) {
            std::hint::black_box(labels::cat(label, &us));
        }
        assert!(by_month.set_from(&cats, &stacks, &minor, 2));
        assert!(!by_month.set_from(&cats, &stacks, &minor, 2));
        assert!(by_month.set_one(3, 1, 7));
        std::hint::black_box(by_month.extent(true));
        assert!(split.set_from(&names, &[4_000, 1_500], 2));
        assert!(split.set_one(1, 1_600));
        std::hint::black_box(split.total());
    });
    assert_eq!(n, 0, "ticks, labels and writes within capacity");

    let grown = allocs(|| {
        let more: Vec<CatLabel> = (0..3).map(|i| CatLabel::text(["A", "B", "C"][i])).collect();
        std::hint::black_box(split.set_from(&more, &[1, 2, 3], 2));
    });
    assert!(
        grown > 1,
        "control: past capacity, the data grows ({grown})"
    );
}
