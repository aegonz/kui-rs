//! The theme's and the builder's workloads (`kui-render-bench ab`'s
//! `widgets/`).
//!
//! The switches run on a board of 1,000 keys in rows of 40 (one in ten
//! Primary) under Soft Rubber, and the builder over 10,000 leaves.
//!
//! - `widgets/feel_switch_1k`: per frame the window's feel switches one
//!   way or back, between Rubber and a feel with another recipe in every
//!   part and finish in the same layouts: Paint re-runs on the 1,000 keys
//!   and nothing else runs (ADR-055's one-period budget, offline).
//! - `widgets/feel_override_1k`: the same between Rubber and a feel whose
//!   Primary key alone differs: Paint re-runs on the 100 Primary keys.
//! - `widgets/scheme_switch_1k`: the window's scheme: one palette range of
//!   both ambient blocks, and no lane runs.
//! - `widgets/reconcile_10k_equal`: `core/reconcile_10k_equal`
//!   through the builder: a root component's view names 10,000 keyed
//!   leaves with `Ui::key(..).add`, all equal, so what the builder adds
//!   over `kids.child` is measured.
//!
//! The frames are `kui_widgets::ab`'s, as the `core/` workloads' are
//! kui-core's (base's copy of this file is built against head's crates),
//! and each asserts its exact visit counts, the segments it wrote again
//! and the palette range it published: a frame that did less stops the
//! run instead of reading as faster.

use std::hint::black_box;

use kui_theme_rubber::RUBBER;
use kui_widgets::ab::{BuilderLoad, ReleaseEaseLoad, ThemeLoad, ThemeStep};
use kui_widgets::feel::{Feel, Finish, Part};

use super::cells::measure;
use super::compare::WorkloadRun;

static OVERRIDE: Feel = RUBBER.derive("bench override").with(
    Part::Key,
    Finish::Primary,
    &crate::scenes::widgets::SWITCH_DOME,
);

/// The theme workloads: name and step.
const THEMES: [(&str, ThemeStep); 3] = [
    ("widgets/feel_switch_1k", ThemeStep::Feel),
    ("widgets/feel_override_1k", ThemeStep::Override),
    ("widgets/scheme_switch_1k", ThemeStep::Scheme),
];

/// The builder's reconcile workload.
const BUILDER: &str = "widgets/reconcile_10k_equal";

/// One key easing its press release among 1,000 mounted keys (`WM1 P2`).
const RELEASE_EASE: &str = "widgets/release_ease_1k";

/// The workloads, in report order.
pub const NAMES: [&str; 5] = [THEMES[0].0, THEMES[1].0, THEMES[2].0, BUILDER, RELEASE_EASE];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    if name == BUILDER {
        let mut load = BuilderLoad::new();
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == RELEASE_EASE {
        let mut load = ReleaseEaseLoad::new();
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    let &(_, step) = THEMES
        .iter()
        .find(|workload| workload.0 == name)
        .unwrap_or_else(|| panic!("no widgets workload is named {name}"));
    let other = if step == ThemeStep::Override {
        &OVERRIDE
    } else {
        &crate::scenes::widgets::SWITCH
    };
    let mut load = ThemeLoad::with_theme(
        step,
        2_048,
        2_048,
        1.0,
        kui_theme_rubber::THEME,
        other,
        crate::scenes::widgets::NIGHT,
    );
    measure(name, advisory, |_| {
        black_box(load.frame());
    })
}
