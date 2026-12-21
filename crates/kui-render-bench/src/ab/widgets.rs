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
//! - `widgets/scheme_switch_ext_1k`: the same with the chart shape's 21
//!   catalog colours registered: the range runs on through the extension
//!   block (135 entries against 114), and no lane runs.
//! - `widgets/palette_switch_1k` and `widgets/palette_switch_ext_1k`: the
//!   window's palette: the ambient accent block (17 entries), then with the
//!   chart shape the extension too (17 + 21), and no lane runs.
//! - `widgets/colour_paint_1k` and `widgets/colour_base_paint_1k`: 1,000
//!   tiles repainted by one cell flip, each painting one catalog colour
//!   (`Look::colour`) or eight through one `Look::colours`: a colour read
//!   is a state lookup with no edge and an add.
//! - `widgets/colour_token_paint_1k`: the one-colour tiles painting a
//!   token (`Look::paint`) instead, for comparison: the difference is what
//!   a colour read costs over a token read.
//! - `widgets/reconcile_10k_equal`: `core/reconcile_10k_equal`
//!   through the builder: a root component's view names 10,000 keyed
//!   leaves with `Ui::key(..).add`, all equal, so what the builder adds
//!   over `kids.child` is measured.
//! - `widgets/declared_part_paint_1k` and its `_styled` and `_lent` arms:
//!   1,000 tiles repainted by one cell flip, painting `KEY`, an app
//!   catalog's part the feel styles, and one whose row `KEY` lends. The
//!   arms stay within +1.00 % instructions of the `KEY` row: a part read
//!   is the same loads in any registered catalog.
//! - `widgets/room_paint_switch`: number fields with steppers, windowed
//!   strips and hints, whose bodies read their parts' rooms from the look
//!   in Paint, switching feel in the same rooms: Paint re-runs on them and
//!   no other lane runs.
//! - `widgets/spinner_tick`: one spinner turning on a page of 1,000 keys:
//!   one Paint a frame, and nothing else. `render/spinner_tick` is the
//!   renderer's share.
//! - `widgets/busy_bar_tick`: one busy bar on that page, a frame at each of
//!   its wakes: one Paint and one Props, its two rows written.
//! - `widgets/field_type_2k`: a focused single-line field of 2,048 bytes
//!   of words, the caret at the end, each frame one keystroke: runs of 16
//!   "x"s typed, then deleted. A keystroke's dispatch, edit, caret stops,
//!   scroll, Paint and Props, with every text it makes already shaped (no
//!   shaping: a new text's shape is not in this row). The row a field's
//!   undo history is measured against (design 2.1 §5.2).
//! - `widgets/field_group_2k`: the same field, each frame "x" and a
//!   Backspace in turn, so each keystroke opens an undo group (its stamp
//!   and its report) and drops the oldest of the 256 its history holds:
//!   the costliest plain keystroke. Its bar (design 2.1 §5.2): at most
//!   twice `widgets/field_type_2k`'s instructions, 0 allocations.
//! - `widgets/field_undo_2k`: the same field, each frame the Edit menu's
//!   Undo or Redo, in turn, of a run of 16 Backspaces. Its bar: at most
//!   `widgets/field_type_2k`'s instructions and 3 %, 0 allocations.
//! - `widgets/field_history_2k`: that field's undo history alone, on its
//!   words with no window: each frame a group typed and one deleted (each
//!   dropping the oldest of 256), then Undo and Redo of the second. The
//!   history's own cost, with a row near its size (design 2.1 §5.2).
//! - `widgets/icon_paint_1k`: a thousand icon widgets at 2x in five
//!   sizes, bound to one cell; each frame it flips to another icon: one
//!   Paint and one glyph written for each, and nothing else.
//! - `widgets/menu_hover_40` and `widgets/menu_hover_256`: a menu of 40
//!   rows (shown whole) and of 256 (cut by the window) open over a small
//!   page, the pointer moving to the next row shown each frame: the
//!   highlight's Props, one row write and no segment (design 1.4 §10, M2).
//! - `widgets/app_root_input`: an `AppRoot` window of 40 buttons and no
//!   tip, one input a frame in turn (a move onto the next button, a press,
//!   its release, a wheel notch nothing takes): an app window's input path,
//!   which its tooltip host's cold side is part of (design 1.4 §7, E5).
//!
//! The frames are `kui_widgets::ab`'s, as the `core/` workloads' are
//! kui-core's (base's copy of this file is built against head's crates),
//! and each asserts its exact visit counts, the segments it wrote again
//! and the palette range it published: a frame that did less stops the
//! run instead of reading as faster.

use std::hint::black_box;
use std::sync::Arc;

use kui_widgets::ab::{
    AppRootInputLoad, BuilderLoad, BusyBarLoad, CHART_SHAPE, ColourArm, ColourPaintLoad,
    DeclaredArm, DeclaredPartPaintLoad, FeelSwitchPartsLoad, FieldStep, FieldTypeLoad,
    HistoryStepLoad, IconPaintLoad, ReleaseEaseLoad, RoomPaintLoad, SchemeFadeLoad, SchemeFadeStep,
    SpinnerLoad, ThemeLoad, ThemeStep,
};
use kui_widgets::list::ab::{ListLoad, ListStep};
use kui_widgets::menu::ab::MenuHoverLoad;

use super::cells::measure;
use super::compare::WorkloadRun;

/// The theme workloads: name and step.
const THEMES: &[(&str, ThemeStep)] = &[
    ("widgets/feel_switch_1k", ThemeStep::Feel),
    ("widgets/feel_override_1k", ThemeStep::Override),
    ("widgets/scheme_switch_1k", ThemeStep::Scheme),
];

/// The theme switches with catalog colours, and the palette switch: name,
/// step, and whether the chart shape's colours are registered.
const COLOUR_THEMES: &[(&str, ThemeStep, bool)] = &[
    ("widgets/scheme_switch_ext_1k", ThemeStep::Scheme, true),
    ("widgets/palette_switch_1k", ThemeStep::Palette, false),
    ("widgets/palette_switch_ext_1k", ThemeStep::Palette, true),
];

/// Catalog colours painted by 1,000 tiles: name and arm.
const COLOURS: &[(&str, ColourArm)] = &[
    ("widgets/colour_paint_1k", ColourArm::One),
    ("widgets/colour_base_paint_1k", ColourArm::Eight),
    ("widgets/colour_token_paint_1k", ColourArm::Token),
];

/// The builder's reconcile workload.
const BUILDER: &str = "widgets/reconcile_10k_equal";

/// One key easing its press release among 1,000 mounted keys (`WM1 P2`).
const RELEASE_EASE: &str = "widgets/release_ease_1k";

/// Scheme cross-fade start + first sampled frame across 5 blocks (`WT2 S5`).
const SCHEME_FADE_START: &str = "widgets/scheme_fade_start_1k";

/// Mid-flight sampled scheme cross-fade frame across 5 blocks (`WT2 S5`).
const SCHEME_FADE_FRAME: &str = "widgets/scheme_fade_frame_1k";

/// Every [`Part`](kui_widgets::feel::Part) of catalog 0 and the panels
/// catalog (all 26 parts × 5 finishes + 4
/// positions × 2 axes on positioned parts) switching feel with 0
/// allocations (`MT-D6 §11` item 11).
const FEEL_SWITCH_PARTS: &str = "widgets/feel_switch_parts";

/// The generic set's 10 parts × 5 finishes (the parts later controls draw)
/// switching feel with 0 allocations ([`FeelSwitchPartsLoad::generic`]).
const FEEL_SWITCH_GENERIC: &str = "widgets/feel_switch_generic";

/// A part read in each registered catalog: name and arm.
const DECLARED: &[(&str, DeclaredArm)] = &[
    ("widgets/declared_part_paint_1k", DeclaredArm::Key),
    ("widgets/declared_part_paint_1k_styled", DeclaredArm::Styled),
    ("widgets/declared_part_paint_1k_lent", DeclaredArm::Lent),
];

/// Bodies that read their parts' rooms in Paint, switching feel
/// ([`RoomPaintLoad`]).
const ROOM_PAINT: &str = "widgets/room_paint_switch";

/// One spinner turning on a page of 1,000 keys ([`SpinnerLoad`]).
const SPINNER_TICK: &str = "widgets/spinner_tick";

/// One busy bar moving on a page of 1,000 keys ([`BusyBarLoad`]).
const BUSY_BAR_TICK: &str = "widgets/busy_bar_tick";

/// A text field's rows (design 2.1 §5.2): a group-opening keystroke, the
/// common keystroke, and an Undo/Redo step ([`FieldTypeLoad`]).
const FIELDS: &[(&str, FieldStep)] = &[
    ("widgets/field_group_2k", FieldStep::Group),
    ("widgets/field_type_2k", FieldStep::Type),
    ("widgets/field_undo_2k", FieldStep::Undo),
];
/// A text field's undo history alone, on its words with no window
/// ([`HistoryStepLoad`]).
const FIELD_HISTORY: &str = "widgets/field_history_2k";
/// A menu's hover step at 40 and 256 rows ([`MenuHoverLoad`]): name and
/// rows.
const MENUS: &[(&str, u32)] = &[
    ("widgets/menu_hover_40", 40),
    ("widgets/menu_hover_256", 256),
];

/// An `AppRoot` window's input, one a frame ([`AppRootInputLoad`]).
const APP_ROOT_INPUT: &str = "widgets/app_root_input";

/// A thousand icon widgets drawing another icon ([`IconPaintLoad`]).
const ICON_PAINT: &str = "widgets/icon_paint_1k";

/// The virtual list's rows (design 1.5 §6.1): a scroll inside a step, a
/// step, a jump and a fling, at three counts whose visits are equal
/// ([`ListLoad`]).
const LISTS: &[(&str, ListStep, u32)] = &[
    ("list/scroll_in_window_1k", ListStep::InWindow, 1_000),
    ("list/scroll_in_window_100k", ListStep::InWindow, 100_000),
    ("list/scroll_in_window_10m", ListStep::InWindow, 10_000_000),
    ("list/step_1k", ListStep::Step, 1_000),
    ("list/step_100k", ListStep::Step, 100_000),
    ("list/step_10m", ListStep::Step, 10_000_000),
    ("list/jump_1k", ListStep::Jump, 1_000),
    ("list/jump_100k", ListStep::Jump, 100_000),
    ("list/jump_10m", ListStep::Jump, 10_000_000),
    ("list/fling_100k", ListStep::Fling, 100_000),
];

/// The workloads, in report order: a slice, as [`super::cells::NAMES`]
/// explains.
pub const NAMES: &[&str] = &[
    THEMES[0].0,
    THEMES[1].0,
    THEMES[2].0,
    BUILDER,
    RELEASE_EASE,
    SCHEME_FADE_START,
    SCHEME_FADE_FRAME,
    FEEL_SWITCH_PARTS,
    FEEL_SWITCH_GENERIC,
    DECLARED[0].0,
    DECLARED[1].0,
    DECLARED[2].0,
    ROOM_PAINT,
    SPINNER_TICK,
    BUSY_BAR_TICK,
    FIELDS[0].0,
    FIELDS[1].0,
    FIELDS[2].0,
    FIELD_HISTORY,
    ICON_PAINT,
    MENUS[0].0,
    MENUS[1].0,
    APP_ROOT_INPUT,
    COLOUR_THEMES[0].0,
    COLOUR_THEMES[1].0,
    COLOUR_THEMES[2].0,
    COLOURS[0].0,
    COLOURS[1].0,
    COLOURS[2].0,
    LISTS[0].0,
    LISTS[1].0,
    LISTS[2].0,
    LISTS[3].0,
    LISTS[4].0,
    LISTS[5].0,
    LISTS[6].0,
    LISTS[7].0,
    LISTS[8].0,
    LISTS[9].0,
];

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
    if let Some(&(_, arm)) = DECLARED.iter().find(|workload| workload.0 == name) {
        let mut load = DeclaredPartPaintLoad::new(arm);
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == ROOM_PAINT {
        let mut load = RoomPaintLoad::new(Arc::new(kui_text::testing::plex_sans()));
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == SPINNER_TICK {
        let mut load = SpinnerLoad::new();
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == BUSY_BAR_TICK {
        let mut load = BusyBarLoad::new();
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if let Some(&(_, step)) = FIELDS.iter().find(|workload| workload.0 == name) {
        let mut load = FieldTypeLoad::of(step, Arc::new(kui_text::testing::plex_sans()));
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == FIELD_HISTORY {
        let mut load = HistoryStepLoad::new();
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == ICON_PAINT {
        return run_icon_paint(name, advisory);
    }
    if let Some(&(_, count)) = MENUS.iter().find(|workload| workload.0 == name) {
        let mut load = MenuHoverLoad::new(count, Arc::new(kui_text::testing::plex_sans()));
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == APP_ROOT_INPUT {
        let mut load = AppRootInputLoad::new(Arc::new(kui_text::testing::plex_sans()));
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if let Some(&(_, step, count)) = LISTS.iter().find(|workload| workload.0 == name) {
        let mut load = ListLoad::new(step, count);
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if let Some(run) = run_colour(name, advisory) {
        return run;
    }
    run_theme(name, advisory)
}

/// Run the theme-switch and scheme-fade workloads (`SCHEME_FADE_*`,
/// `FEEL_SWITCH_*`, [`THEMES`]).
fn run_theme(name: &str, advisory: bool) -> WorkloadRun {
    if name == SCHEME_FADE_START || name == SCHEME_FADE_FRAME {
        let step = if name == SCHEME_FADE_START {
            SchemeFadeStep::Start
        } else {
            SchemeFadeStep::Frame
        };
        let mut load = SchemeFadeLoad::with_theme(
            step,
            kui_theme_rubber::THEME,
            crate::scenes::widgets::NIGHT,
        );
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    if name == FEEL_SWITCH_PARTS || name == FEEL_SWITCH_GENERIC {
        let mut load = if name == FEEL_SWITCH_PARTS {
            FeelSwitchPartsLoad::new()
        } else {
            FeelSwitchPartsLoad::generic()
        };
        return measure(name, advisory, |_| {
            black_box(load.frame());
        });
    }
    let &(_, step) = THEMES
        .iter()
        .find(|workload| workload.0 == name)
        .unwrap_or_else(|| panic!("no widgets workload is named {name}"));
    let other = if step == ThemeStep::Override {
        &crate::scenes::widgets::OVERRIDE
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

/// Run `widgets/icon_paint_1k` ([`IconPaintLoad`]).
fn run_icon_paint(name: &str, advisory: bool) -> WorkloadRun {
    let fonts = kui_text::FontLibrary::builder()
        .system_fonts(kui_text::SystemFonts::None)
        .font_data(kui_text::testing::PLEX_SANS)
        .default_family(kui_text::testing::PLEX_SANS_FAMILY)
        .icon_sets(&[&kui_text::testing::TEST_ICONS])
        .build();
    let mut load = IconPaintLoad::new(Arc::new(fonts), kui_text::testing::TEST_ICONS.id);
    measure(name, advisory, |_| {
        black_box(load.frame());
    })
}

/// Run the catalog colour workload `name` (in [`COLOURS`] or
/// [`COLOUR_THEMES`]); `None` for any other name.
fn run_colour(name: &str, advisory: bool) -> Option<WorkloadRun> {
    if let Some(&(_, arm)) = COLOURS.iter().find(|workload| workload.0 == name) {
        let mut load = ColourPaintLoad::new(arm);
        return Some(measure(name, advisory, |_| {
            black_box(load.frame());
        }));
    }
    let &(_, step, colours) = COLOUR_THEMES.iter().find(|workload| workload.0 == name)?;
    let catalogs: &[&'static kui_widgets::catalog::Catalog] =
        if colours { &[&CHART_SHAPE] } else { &[] };
    let mut load = ThemeLoad::with_catalogs(
        step,
        2_048,
        2_048,
        1.0,
        kui_theme_rubber::THEME,
        &crate::scenes::widgets::SWITCH,
        crate::scenes::widgets::NIGHT,
        catalogs,
    );
    Some(measure(name, advisory, |_| {
        black_box(load.frame());
    }))
}

#[cfg(test)]
mod tests {
    use super::{COLOUR_THEMES, COLOURS, DECLARED, FIELDS, LISTS, MENUS, NAMES, THEMES};

    /// Every theme and declared-part row is listed in [`NAMES`] exactly
    /// once, as `cells`' tables are.
    #[test]
    fn every_theme_row_is_listed_once() {
        for name in THEMES
            .iter()
            .map(|w| w.0)
            .chain(DECLARED.iter().map(|w| w.0))
            .chain(FIELDS.iter().map(|w| w.0))
            .chain(LISTS.iter().map(|w| w.0))
            .chain(MENUS.iter().map(|w| w.0))
            .chain(COLOUR_THEMES.iter().map(|w| w.0))
            .chain(COLOURS.iter().map(|w| w.0))
        {
            let listed = NAMES.iter().filter(|&&listed| listed == name).count();
            assert_eq!(listed, 1, "{name} is listed {listed} times in NAMES");
        }
    }
}
