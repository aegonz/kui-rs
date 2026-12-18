//! The chart's data in a window's state (the design's test 8): a write of
//! equal contents through `Local::edit_if` marks no reader; a change marks
//! them once. Category labels are written in the locale.

use kui_chart::labels;
use kui_chart::locale::{CivilDate, Locale};
use kui_chart::{CatLabel, Cats, Month, Slices};
use kui_core::cells::Local;
use kui_core::phase::{Config, Marks, Phases, StateId};
use kui_locale::testing::fixture;

kui_core::state! {
    /// What a chart reads: bars and a donut.
    pub struct Board {
        pub by_month: Local<Cats>,
        pub split: Local<Slices>,
    }
}

const STACKS: [&str; 2] = ["North", "South"];
const MINOR: [i64; 6] = [10_000, 2_500, 9_000, 3_100, 9_500, 2_800];

fn months() -> Vec<CatLabel> {
    (1..=3)
        .map(|m| CatLabel::Month(Month::new(2026, m).unwrap()))
        .collect()
}

fn stacks() -> Vec<CatLabel> {
    STACKS.iter().map(|n| CatLabel::text(n)).collect()
}

fn slices() -> Vec<CatLabel> {
    ["East", "West"].iter().map(|n| CatLabel::text(n)).collect()
}

/// A board made already holding its data: no edit, so no mark waits.
fn board(phases: &mut Phases) -> StateId<Board> {
    let mut by_month = Cats::with_capacity(12, 4);
    by_month.set_from(&months(), &stacks(), &MINOR, 2);
    let mut split = Slices::with_capacity(8);
    split.set_from(&slices(), &[4_000, 1_500], 2);
    phases.lease().insert_state(|cx| Board {
        by_month: cx.local(by_month),
        split: cx.local(split),
    })
}

/// Writes through `edit_if` and reads whether either cell is marked.
fn write(
    phases: &mut Phases,
    st: StateId<Board>,
    f: impl FnOnce(&mut Board, &mut Marks) -> bool,
) -> (bool, bool) {
    phases
        .lease()
        .update(st, |b, marks| {
            let changed = f(b, marks);
            (changed, b.by_month.marked(marks) || b.split.marked(marks))
        })
        .expect("the board is there")
}

/// Test 8: `set_from` and `set_one` of equal contents return false, so
/// `edit_if` marks nothing; a changed amount or label marks the cell (the
/// controls).
#[test]
fn equal_contents_mark_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = board(&mut phases);
    let equal = write(&mut phases, st, |b, marks| {
        let (cats, stacks) = (months(), stacks());
        let a = b.by_month.edit_if(marks, |c| {
            let ch = c.set_from(&cats, &stacks, &MINOR, 2);
            (ch, ch)
        });
        let o = b.by_month.edit_if(marks, |c| {
            let ch = c.set_one(1, 0, MINOR[2]);
            (ch, ch)
        });
        let s = b.split.edit_if(marks, |s| {
            let ch = s.set_from(&slices(), &[4_000, 1_500], 2);
            (ch, ch)
        });
        let p = b.split.edit_if(marks, |s| {
            let ch = s.set_one(0, 4_000);
            (ch, ch)
        });
        a || o || s || p
    });
    assert_eq!(equal, (false, false), "equal contents: no change, no mark");

    let mut other = Phases::new(Config::default(), || {}, ());
    let st = board(&mut other);
    let one = write(&mut other, st, |b, marks| {
        b.by_month.edit_if(marks, |c| {
            let ch = c.set_one(2, 1, 2_801);
            (ch, ch)
        })
    });
    assert_eq!(one, (true, true), "control: a changed amount marks");

    let mut renamed = Phases::new(Config::default(), || {}, ());
    let st = board(&mut renamed);
    let label = write(&mut renamed, st, |b, marks| {
        let mut cats = months();
        cats[0] = CatLabel::text("Spring");
        let stacks = stacks();
        b.by_month.edit_if(marks, |c| {
            let ch = c.set_from(&cats, &stacks, &MINOR, 2);
            (ch, ch)
        })
    });
    assert_eq!(label, (true, true), "control: a changed label marks");

    let mut part = Phases::new(Config::default(), || {}, ());
    let st = board(&mut part);
    let slice = write(&mut part, st, |b, marks| {
        b.split.edit_if(marks, |s| {
            let ch = s.set_one(1, 1_501);
            (ch, ch)
        })
    });
    assert_eq!(slice, (true, true), "control: a changed slice marks");
}

/// Month and day keys are written in the locale, names as given.
#[test]
fn category_labels_follow_the_locale() {
    let (us, de) = (
        Locale::from_raw(&fixture("en_US").raw).0,
        Locale::from_raw(&fixture("de_DE").raw).0,
    );
    let march = CatLabel::Month(Month::new(2026, 3).unwrap());
    let day = CatLabel::Day(CivilDate::new(2026, 3, 14).unwrap());
    let name = CatLabel::text("North");
    assert_eq!(labels::cat(&march, &us).as_str(), "Mar 2026");
    assert_eq!(labels::cat(&day, &us).as_str(), "Mar 14");
    assert_eq!(labels::cat(&name, &us).as_str(), "North");
    assert_ne!(
        labels::cat(&march, &de).as_str(),
        labels::cat(&march, &us).as_str(),
        "the month is written in German"
    );
    assert_eq!(labels::cat(&name, &de).as_str(), "North");
}
