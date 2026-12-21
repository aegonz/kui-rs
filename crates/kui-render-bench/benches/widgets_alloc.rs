//! The widgets' rebind rows for `cargo perfcheck`: `widgets/rebind_1k_buttons`,
//! 1,000 labelled buttons with actions whose parent's view re-runs each frame
//! and rebinds every one with equal props (`kui_widgets::ab::RebindLoad`),
//! and its control, `widgets/rebind_1k_buttons_one_changed`, where one
//! button's finish alternates so its node repaints.
//!
//! The equal row is the compare path that a change to widget props, actions
//! or the builder reshapes. All 1,000 labels are one shared `&'static str`,
//! so each label compare returns on its pointer; the rows do not time a byte
//! compare of distinct labels. Each frame asserts its own counts (the view ran,
//! every node was compared, only the changed button ran a lane), so a row
//! that did less stops instead of reading as faster.
//!
//! `widgets/feel_switch_parts` switches the feel over every part, and
//! `widgets/feel_switch_generic` over the generic set's (the parts later
//! controls draw: the checkbox's first), and
//! `widgets/declared_part_paint_1k` with its `_styled` and `_lent` arms
//! repaints 1,000 tiles painting `KEY`, an app catalog's part the feel
//! styles, and one whose row `KEY` lends (`kui_widgets::ab::DeclaredArm`).
//!
//! `widgets/menu_hover_40` moves the pointer to the next row of a 40-row
//! menu open over a small page each frame: the highlight's Props and one
//! row write (`kui_widgets::menu::ab::MenuHoverLoad`).
//!
//! `widgets/field_type_2k` types runs of 16 "x"s at the end of a focused
//! field of 2,048 bytes and deletes them, one keystroke a frame, every text
//! it makes already shaped; it warms past an undo history's bound before
//! it counts (`kui_widgets::ab::FieldTypeLoad`). `widgets/field_group_2k`
//! types "x" and a Backspace in turn, each a group of its own at the
//! history's bound, and `widgets/field_undo_2k` undoes and redoes a run of
//! Backspaces (`kui_widgets::ab::FieldStep`). `widgets/field_history_2k`
//! runs that history's own steps with no window: a group typed, one
//! deleted, an Undo and a Redo (`kui_widgets::ab::HistoryStepLoad`).
//!
//! `widgets/owned_state_churn_100` replaces 100 rows, each a component with
//! a state of its own, in every frame (`kui_widgets::ab::OwnedChurnLoad`).
//!
//! `widgets/spinner_tick` turns one spinner on a page of 1,000 keys, a
//! 120 Hz refresh a frame (`kui_widgets::ab::SpinnerLoad`), and
//! `widgets/busy_bar_tick` moves one busy bar on that page, a frame at each
//! of its wakes (`kui_widgets::ab::BusyBarLoad`).
//!
//! `widgets/icon_paint_1k` draws 1,000 icon widgets again, each frame
//! another icon (`kui_widgets::ab::IconPaintLoad`).
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample of frames
//! after a warm-up, so its counts are exact; kui-widgets'
//! `tests/allocations.rs` asserts the same frames allocate nothing.
//! Criterion then times one frame. Wall time is advisory (ADR-001).

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_widgets::ab::{
    BusyBarLoad, DeclaredArm, DeclaredPartPaintLoad, FeelSwitchPartsLoad, IconPaintLoad,
    OwnedChurnLoad, RebindLoad, RebindStep, SpinnerLoad,
};
use kui_widgets::ab::{FieldStep, FieldTypeLoad, HistoryStepLoad};
use kui_widgets::menu::ab::MenuHoverLoad;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Frames before the sample.
const WARMUP_FRAMES: u64 = 64;
/// Frames in the allocation sample.
const SAMPLE_FRAMES: u64 = 240;

/// The counts of `frame` over [`SAMPLE_FRAMES`] frames, after the warm-up.
fn sample<T>(mut frame: impl FnMut() -> T) -> AllocTotals {
    for _ in 0..WARMUP_FRAMES {
        black_box(frame());
    }
    let start = Snapshot::now();
    for _ in 0..SAMPLE_FRAMES {
        black_box(frame());
    }
    let counts = Snapshot::now().since(start).region(0);
    AllocTotals {
        iters: SAMPLE_FRAMES,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

/// Criterion's group of wall-time rows.
type Group<'a> = criterion::BenchmarkGroup<'a, criterion::measurement::WallTime>;

/// One row, `widgets/<name>`: its load is made on the first call (`make`),
/// so listing the rows builds nothing; that call prints its allocation
/// counts, then Criterion times one `frame`.
fn row<L, T>(group: &mut Group<'_>, name: &str, make: impl Fn() -> L, frame: fn(&mut L) -> T) {
    let id = format!("widgets/{name}");
    let mut load: Option<L> = None;
    group.bench_function(name, move |b| {
        let load = match &mut load {
            Some(load) => load,
            empty => {
                let mut load = make();
                let totals = sample(|| frame(&mut load));
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&id, &totals)
                );
                empty.insert(load)
            }
        };
        b.iter(|| black_box(frame(load)));
    });
}

/// A rebind row's load, on the rubber theme.
fn rebind(step: RebindStep) -> RebindLoad {
    let fonts = Arc::new(kui_text::testing::plex_sans_with(
        kui_theme_rubber::RUBBER_GLYPHS.sets(),
    ));
    RebindLoad::with_theme(step, fonts, kui_theme_rubber::THEME)
}

/// `widgets/icon_paint_1k`'s load: IBM Plex Sans and kui-text's test icon
/// set.
fn icons() -> IconPaintLoad {
    let fonts = kui_text::FontLibrary::builder()
        .system_fonts(kui_text::SystemFonts::None)
        .font_data(kui_text::testing::PLEX_SANS)
        .default_family(kui_text::testing::PLEX_SANS_FAMILY)
        .icon_sets(&[&kui_text::testing::TEST_ICONS])
        .build();
    IconPaintLoad::new(Arc::new(fonts), kui_text::testing::TEST_ICONS.id)
}

fn widgets_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("widgets");
    let equal = || rebind(RebindStep::Equal);
    row(&mut group, "rebind_1k_buttons", equal, RebindLoad::frame);
    let one = || rebind(RebindStep::OneChanged);
    row(
        &mut group,
        "rebind_1k_buttons_one_changed",
        one,
        RebindLoad::frame,
    );
    row(
        &mut group,
        "owned_state_churn_100",
        OwnedChurnLoad::new,
        OwnedChurnLoad::frame,
    );
    row(
        &mut group,
        "feel_switch_parts",
        FeelSwitchPartsLoad::new,
        FeelSwitchPartsLoad::frame,
    );
    row(
        &mut group,
        "feel_switch_generic",
        FeelSwitchPartsLoad::generic,
        FeelSwitchPartsLoad::frame,
    );
    row(
        &mut group,
        "spinner_tick",
        SpinnerLoad::new,
        SpinnerLoad::frame,
    );
    row(
        &mut group,
        "busy_bar_tick",
        BusyBarLoad::new,
        BusyBarLoad::frame,
    );
    row(&mut group, "icon_paint_1k", icons, IconPaintLoad::frame);
    for (name, arm) in [
        ("declared_part_paint_1k", DeclaredArm::Key),
        ("declared_part_paint_1k_styled", DeclaredArm::Styled),
        ("declared_part_paint_1k_lent", DeclaredArm::Lent),
    ] {
        let declared = move || DeclaredPartPaintLoad::new(arm);
        row(&mut group, name, declared, DeclaredPartPaintLoad::frame);
    }
    let menu = || MenuHoverLoad::new(40, Arc::new(kui_text::testing::plex_sans()));
    row(&mut group, "menu_hover_40", menu, MenuHoverLoad::frame);
    for (name, step) in [
        ("field_group_2k", FieldStep::Group),
        ("field_type_2k", FieldStep::Type),
        ("field_undo_2k", FieldStep::Undo),
    ] {
        let field = move || FieldTypeLoad::of(step, Arc::new(kui_text::testing::plex_sans()));
        row(&mut group, name, field, FieldTypeLoad::frame);
    }
    row(
        &mut group,
        "field_history_2k",
        HistoryStepLoad::new,
        HistoryStepLoad::frame,
    );
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = widgets_alloc
);
criterion_main!(benches);
