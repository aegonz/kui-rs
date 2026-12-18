//! The state model's workloads (`kui-render-bench ab`'s `core/`).
//!
//! - `core/cell_store`: per frame, a store and a read of each cell kind of
//!   `kui-core` (a `Local` edit, a `Latest` store and read, a `Shared`
//!   publication recycled in place and read), one inbox burst of 64 ticks
//!   pushed and drained whole, and the changed bits taken. Writer and
//!   reader run on this thread, so the counts are the cells' own work with
//!   no other thread's timing in them; the wake does nothing.
//! - `core/cell_store_equal`: per frame, a store of each value cell kind
//!   equal to its value (a `Local` set, a `Latest` store, a 64-word
//!   `Shared` store refilled in a recycled buffer and compared whole), the
//!   drain, which finds nothing, and a read of each cell: what an equal
//!   store costs, compare included.
//! - `core/rows_{1k,4k}_{none,1pct,all}`: a window's cell rows over 1,024
//!   or 4,096 cells, half `Latest` (one word) and half `Shared`, each with
//!   its row from a first read before the frames. Per frame, none, 1 % or
//!   all of the cells are stored, the drain (`Rows::take`) captures them,
//!   and each changed cell's readers read it twice from its row.
//! - `core/layout_leaf_1k`, `core/layout_resize_1k`, and
//!   `core/layout_resize_100k`: a `Flex` column of 32 (or 3,125 for 100k,
//!   100,002 nodes / 4.8 MB `Entry` column past L2 cache) `Flex` rows of a
//!   flex leaf and 30 bars. Per frame, one bar's width changes (the bar, its
//!   row and the row's flex leaf run Measure), or the viewport widens by a
//!   device pixel (every row and flex leaf run, W5's step); then Build to
//!   Props. `layout_resize_100k` measures 60 frames after 20.
//! - `core/layout_boxed_1k`: a window of 1,002 nodes, a `Flex` column of
//!   1,000 leaves each given `BoxProps::width(120)` whose height ticks per
//!   frame (1,000 `boxed_inner` clamps, 1,001 Measure visits, half of
//!   1,000 `SizedBox` + leaf pairs); then Build to Props.
//! - `core/layout_grid_auto_1k`: a window of 1,026 nodes, a `Grid` of 8
//!   auto columns of 128 bars. Per frame, one bar's width changes its
//!   column's: the grid asks each bar its width in dry mode (1,024 dry
//!   runs) and commits the column's 128 bars; then Build to Props.
//! - `core/layout_text_1k` and `core/layout_text_resize_1k`: a window of
//!   1,002 nodes, a `Flex` column of 1,000 labels measured through the
//!   window's text engine (IBM Plex Sans): a hundred prices, ten wrapping
//!   notes, and names. Per frame the prices tick a cent (their Measure and
//!   Paint run, and their shapes are cached), or the viewport widens by a
//!   device pixel (every label runs, and each note is shaped at the new
//!   width; 240 frames after 60, as each frame shapes; advisory), or over
//!   eight widths seen before (`_seen_`: every shape a hit), or with each
//!   note on one line, cut with an ellipsis at each new width (`_cut_`; 240
//!   frames after 60; advisory), or that cut resize stepping 397 device
//!   pixels a frame, to a width far from the last and not seen before
//!   (`_cut_jump_`: every frame cuts every note; 240 frames after 60;
//!   advisory), or with each note bold in a family with no bold face, so
//!   its glyphs are keyed at the weight the face draws, not the one asked
//!   (`_bold_`; 240 frames after 60; advisory); then Build to Props.
//! - `core/layout_text_decorated_1k`: the tick window with its hundred
//!   prices struck through and a hundred names underlined (with
//!   descenders, so the underline is cut), those 200 labels drawing their
//!   text. Per frame the prices tick a cent (Measure and Paint; each is
//!   written, its glyph run and one line record) and the names paint again
//!   at the same text (their underline pieces as their shape keeps them,
//!   made once from its ink cuts; nothing written); then Build to Props.
//! - `core/layout_text_paint_1k` (F-738): the same window with those 200
//!   labels' styles undecorated, so they paint plain shaped text: the path
//!   every label's repaint takes, which no other gating row paints.
//! - `core/layout_text_tofu_resize_1k` and
//!   `core/layout_text_tofu_basic_resize_1k` (F-741): the resize, over
//!   IBM Plex Sans and the curated host fonts, each note holding U+27F3
//!   (only Apple Symbols has it) and U+0378 (no face has it), its notes
//!   shaped with Advanced or Basic shaping, so each note's shape walks the
//!   fallback faces at each new width (240 frames after 60; advisory).
//! - `core/numeric_decorated_1k`, `core/numeric_decorated_2x_1k`: the tick
//!   window at scale 1 and 2 with its hundred prices made amounts
//!   past a thousand drawn from their numeric table, fifty struck through and
//!   fifty underlined in brackets (cut at the brackets and the comma).
//!   Per frame the amounts tick a cent (Measure and Paint from the table,
//!   no shape; each is written, its glyph run and its line records); then
//!   Build to Props.
//! - `core/icons_1k`: a thousand icons at 2x, each its own segment, in
//!   five sizes. Per frame each takes another ink: its Paint runs and is
//!   written, one glyph placed from the icon tables.
//! - `core/pointer_1k`: a window of 1,000 tiles that take the pointer, in
//!   rows of 32 under one root, which keeps a hit index over them. Per
//!   frame, one pointer move into another tile, its dispatch (the hit
//!   test, the hover chain's leave and enter), the frame, and the hover's
//!   re-test after the present, which keeps the index.
//! - `core/hit_100k`: the same over a column of 100,000 tiles.
//! - `core/hit_100k_append`: the same column, with one tile mounted last
//!   by a lease each frame (a tape) and the pointer over the first: the
//!   hit tests the new tile alone (the tail rule), then asks the index;
//!   the frame lays the new tile out, and the re-test after the present
//!   extends the index by its leaf. It measures 240 frames after 60, since
//!   each frame measures and places the column's 100,000 children again.
//! - `core/hit_10k_move`: a column of 10,000 tiles, with one tile moved by
//!   a lease each frame (8 places down, then back) before the pointer's
//!   move: what a drag that reorders a list costs the hit index, which
//!   follows the move, and the column's layout.
//! - `core/focus_1k`: a window of 1,000 tiles that take the pointer and
//!   the focus, in rows of 32. Per frame, a click on a tile spread over
//!   the board, which focuses it (its down and up, the focus events and
//!   the click), or, on alternate frames, a Tab key's press and release,
//!   which moves the focus to the next tile, its scan passing every tile
//!   before it in tree order; then the frame, and the hover's re-test
//!   after the present.
//! - `core/focus_tabs_1k`: four tab pages of 250 focusable tiles each
//!   (1,000 page fields) between an always-shown header and footer field,
//!   with three pages (750 fields) hidden by skipped Measure. Each 4-frame
//!   cycle Tabs forward and backward across hidden pages (Tab's second
//!   scan, `tab_walk`, passes them), then focuses a field on the active page
//!   and switches tabs so a hide and show run with `check_hidden` focus
//!   fallback (F-626).
//! - `core/focus_scopes_1k`: Tab with Full Keyboard Access off between a
//!   header and a footer field, past 31 toolbars (focus scopes marked as
//!   controls, 32 controls each), into a scope of 32 fields at the one the
//!   focus left last, two arrow steps in it, past 8 rows of 32 labels that
//!   take no focus, and along a row of 8 fields with a Tab order of its
//!   own, back and forth: 4 frames a cycle.
//! - `core/focus_scopes_1k_unmarked`: the same window and frames with the
//!   toolbars not marked as controls, so Tab picks each, finds no member it
//!   can take and passes it in its second scan: the price of a scope of
//!   controls left unmarked.
//! - `core/key_route`: a focused leaf 8 levels deep beneath alternating
//!   `KEYS` and plain ancestors with no `HOTKEYS` node mounted; per frame
//!   one unhandled key press and release along the key route (MT-D2 §6.1).
//! - `core/key_route_typing` and `core/key_route_both`: the same tree with
//!   a `HOTKEYS` node whose 32 sorted early rows a press searches first.
//!   `typing` focuses a text-entry leaf that handles the key (the early
//!   search misses, the leaf takes the press on the route and its release
//!   directly); `both` sends a press no node handles, through the early
//!   pass, the route and the last stop.
//! - `core/key_route_deadline`: `core/key_route`'s window with the leaf
//!   holding a node deadline an hour away; per frame a pointer move over
//!   the leaf, then the press and release, every dispatch armed and none
//!   due (1.3 P0).
//! - `core/key_route_unfocused`, `_home`, `_homes_4` and `_stale_4`: the
//!   same press and release with nothing focused (F-932's no-focus route),
//!   in `core/key_route`'s wrappers over a deck of four pages, each with a
//!   `KEYS` leaf; only the first page is awake. `unfocused` names no key
//!   home (the press goes to the root); `home` names the first page's leaf,
//!   which hears it first; `homes_4` names all four, so the press passes
//!   over the three sleeping ones to the oldest; `stale_4` names the four
//!   and unmounts them, so it passes over four stale ids to the root. Each
//!   checks its route in debug builds.
//! - `core/reconcile_10k_{equal,one,move,move_down}`: a root that
//!   reconciles 10,000 keyed children, each bound to a `u64` its Paint
//!   reads. Per frame the root's Build re-runs and compares every child:
//!   all equal (each skipped), one unequal, whose Paint alone re-runs, or
//!   one moved 8 places up, which the reconcile does in one move, or 8
//!   places down, which it does in two long ones (behind the unnamed
//!   children, then back). What a parent's re-run costs a child, compare
//!   included.
//! - `core/paint_{tick,equal,full}`: a window's phases over the paint
//!   floor's chart-shaped desk (six charts of 16 chunk segments of 32 bars, a
//!   grid, a strip and an overlay crosshair), with no renderer. Per frame,
//!   `tick` moves the tick on (each chart's live chunk re-records, the
//!   crosshair moves by its origin row), `equal` re-paints every chunk to
//!   the records it holds (the cutoff writes nothing), and `full` replays
//!   every segment, origin row and the palette.
//! - `core/paint_tick_full`: the same desk, each frame a tick and FULL, as
//!   a renderer's resync of a live window is: each FULL replays the live
//!   chunks the tick wrote since the last, and the rest from the store.
//! - `core/paint_first_full` and `core/paint_second_full`: a fresh desk
//!   window's first frame, FULL (every Paint runs, every chunk is written
//!   and its runs kept, and the scratch, the store and the delta, made with
//!   an app window's room, grow), or its second, FULL with nothing written
//!   since the first. Each measured frame is its own interval, after its
//!   window is made (and, for the second, its first frame run) outside it;
//!   240 frames after 60.
//! - `core/paint_wake_{frame,128}`: a window's phases whose frames are
//!   sampled a refresh apart, with one node, or 128, whose Paint asks for
//!   the next frame and draws the same rect. Per frame each wake fires,
//!   its Paint runs (the cutoff writes nothing) and stores the next: what
//!   a Paint wake costs a frame, per node.
//! - `core/paint_wake_sparse`: 128 such nodes, one asking for the next
//!   frame and the rest pending an hour out: each frame's fire scans the
//!   due wake's block and skips the other (F-633).
//! - `core/paint_wake_scroll{,_pending,_outside}` and `core/paint_scroll`: a port
//!   scrolled a point a frame over 64 tiles that declare Paint wakes with
//!   none pending, with every one pending an hour out (each scroll tests
//!   their view), with 128 more pending an hour out outside the port (F-630:
//!   each scroll tests only the 64 below it), or that declare none (the control).
//! - `core/paint_wake_resize_pending`: 128 such nodes pending an hour out,
//!   64 nodes with a one-shot in flight, and a label in a fixed box that
//!   resizes each frame: what a resize far from every wake costs.
//! - `core/paint_wake_move_all`: 128 such nodes pending an hour out in one
//!   group that moves a point each frame: what a move of the node holding
//!   every pending wake costs.
//! - `core/chain_tick_{pct10,pct100,sub}`: a table of 1,000
//!   fixed-column numeric cells painted through `PaintCx::numeric`, each
//!   price a `Memo<NumBuf>` of its `f64`. Per frame 10 % or all of the
//!   prices move a cent (their memo formats, Measure and Paint run), or
//!   all move within the cent (`sub`: every memo formats and backdates, so
//!   nothing else runs).
//! - `core/chain_tick_locale`: the same 1,000 fixed cells as money in
//!   en_DE's figures (a `Memo<Figure>` each, drawn through the figure
//!   verb: the body from the numeric table, the currency and the space
//!   before it from the window's affix cache, one glyph run; measured
//!   once, as `pct100`'s), every price a new cent each frame: read beside
//!   `pct100`, what a locale's figure costs per placed glyph.
//! - `core/num_format`: the number formatter alone, 1,000 `Num::format`
//!   calls a frame (decimals, grouped totals, signed percents, integers).
//! - `core/palette_equal`: a palette write of 105 entries from slot 1
//!   equal to those held (a scheme switch between two schemes of the same
//!   chrome), then the frame, on a window with no node.
//! - `core/caret_stops`: 100 one-line ASCII labels shaped once; per frame
//!   each label's caret stops read from its shape, as a field does on an
//!   edit (the paragraph-separator guard and its per-grapheme byte map).
//! - `core/oneshot_hidden_64`: 64 live one-shots under a hidden pane beside
//!   one visible sibling whose `Props` runs every frame (F-627).
//! - `core/loop_scroll_outside`, `core/loop_move_outside`: 128 looping
//!   animations in view, each waiting for its next step, beside a port
//!   scrolled a point a frame over 64 plain tiles, or a group of 64 plain
//!   tiles its parent moves a point a frame: each frame owes the loops'
//!   visibility sync. `core/loop_toggle`: the last of 128 loops cancelled
//!   and registered again by turns. `core/loop_move_all`: the 128 loops
//!   under a group its parent moves a point a frame, each frame re-testing
//!   every loop (F-631).
//!
//! The frames themselves are `kui_core::ab`'s: base's copy of this file is
//! built against head's `kui-core`, so it names none of the cells' API, and
//! a PR that changes the cells changes those bodies and is measured as a
//! product change.
//!
//! One measured interval covers every measured frame, as the host's
//! workloads do: a frame is a few thousand instructions, so the counters'
//! own system calls would be a large share of a per-frame interval.

use std::hint::black_box;
use std::sync::Arc;

use kui_core::ab::{
    BoxedLoad, CaretLoad, CellStore, CellStoreEqual, ChainFigureLoad, ChainTickArm, ChainTickLoad,
    DecoratedTextLoad, FocusLoad, FocusScopesLoad, FocusTabsLoad, FreshKind, FreshPaintLoad,
    GridLoad, HiddenOneshotLoad, HitLoad, IconLoad, KeyRouteDeadlineLoad, KeyRouteHotkeysLoad,
    KeyRouteLoad, KeyRouteUnfocusedLoad, LayoutLoad, LayoutStep, LoopOutsideKind, LoopOutsideLoad,
    NumFormatLoad, NumericDecoratedLoad, PaintKind, PaintLoad, PaintWakeKind, PaintWakeLoad,
    PaletteLoad, ReconcileLoad, RowsLoad, TextLoad, TextStep, UnfocusedHomes,
};
use kui_locale::Locale;
use kui_locale::testing::fixture;
use kui_text::FontLibrary;
use kui_types::catalog::CatalogId;

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};

/// Unmeasured frames before the measured ones.
const WARMUP: u64 = 600;
/// Measured frames.
const FRAMES: u64 = 2_400;

/// The cell-row workloads: name, cells, and cells of each kind stored a
/// frame.
const ROWS: &[(&str, usize, usize)] = &[
    ("core/rows_1k_none", 1_024, 0),
    ("core/rows_1k_1pct", 1_024, 5),
    ("core/rows_1k_all", 1_024, 512),
    ("core/rows_4k_none", 4_096, 0),
    ("core/rows_4k_1pct", 4_096, 20),
    ("core/rows_4k_all", 4_096, 2_048),
];

/// The layout workloads: name and step.
const LAYOUT: &[(&str, LayoutStep)] = &[
    ("core/layout_leaf_1k", LayoutStep::Leaf),
    ("core/layout_resize_1k", LayoutStep::Resize),
    ("core/layout_resize_100k", LayoutStep::Resize100k),
];

/// The boxed-leaf layout workload (1,000 `BoxProps`-sized leaves).
const BOXED: &str = "core/layout_boxed_1k";

/// The auto-sized grid's workload.
const GRID: &str = "core/layout_grid_auto_1k";

/// The text layout workloads: name and step.
const TEXT: &[(&str, TextStep)] = &[
    ("core/layout_text_1k", TextStep::Tick),
    ("core/layout_text_resize_1k", TextStep::Resize),
    ("core/layout_text_resize_seen_1k", TextStep::ResizeSeen),
];
/// The resize with each note on one line, cut at each new width.
const TEXT_CUT: &str = "core/layout_text_resize_cut_1k";
/// The cut resize stepping 397 device pixels a frame: every frame cuts.
const TEXT_CUT_JUMP: &str = "core/layout_text_resize_cut_jump_1k";
/// A text window's constructor.
type MakeText = fn(Arc<FontLibrary>) -> TextLoad;
/// The resize with its notes bold in a family with no bold face.
const TEXT_BOLD: &str = "core/layout_text_resize_bold_1k";
/// A text window's library.
type Fonts = fn() -> FontLibrary;
/// The resizes built by a constructor: name, window and library. The cut
/// resizes and the bold one over IBM Plex Sans alone, then the resizes
/// whose notes hold characters the fonts lack (F-741), over the curated
/// host fonts too.
const TEXT_MADE: &[(&str, MakeText, Fonts)] = &[
    (TEXT_CUT, TextLoad::resize_cut, kui_text::testing::plex_sans),
    (
        TEXT_CUT_JUMP,
        TextLoad::resize_cut_jump,
        kui_text::testing::plex_sans,
    ),
    (
        TEXT_BOLD,
        TextLoad::resize_bold,
        kui_text::testing::plex_sans,
    ),
    (
        "core/layout_text_tofu_resize_1k",
        TextLoad::tofu_resize,
        kui_text::testing::plex_sans_over_host,
    ),
    (
        "core/layout_text_tofu_basic_resize_1k",
        TextLoad::tofu_basic_resize,
        kui_text::testing::plex_sans_over_host,
    ),
];
/// The tick with its prices struck through and a hundred names
/// underlined.
const TEXT_DECORATED: &str = "core/layout_text_decorated_1k";
/// Its undecorated twin: the same 200 labels painting plain shaped text.
const TEXT_PAINT: &str = "core/layout_text_paint_1k";
/// The tick with its prices made amounts from their numeric table, struck
/// through and underlined by turns: name and scale.
const NUMERIC_DECORATED: &[(&str, f32)] = &[
    ("core/numeric_decorated_1k", 1.0),
    ("core/numeric_decorated_2x_1k", 2.0),
];

/// A thousand icons painted again.
const ICONS: &str = "core/icons_1k";

/// The hit-test workloads.
const HITS: &[&str] = &[
    "core/pointer_1k",
    "core/hit_100k",
    "core/hit_100k_append",
    "core/hit_10k_move",
];

/// The click, Tab, and key-route workloads.
const FOCUS: &str = "core/focus_1k";
const FOCUS_TABS: &str = "core/focus_tabs_1k";
const FOCUS_SCOPES: &str = "core/focus_scopes_1k";
const FOCUS_SCOPES_UNMARKED: &str = "core/focus_scopes_1k_unmarked";
const KEY_ROUTE: &str = "core/key_route";
const KEY_ROUTE_TYPING: &str = "core/key_route_typing";
const KEY_ROUTE_BOTH: &str = "core/key_route_both";
const KEY_ROUTE_DEADLINE: &str = "core/key_route_deadline";
/// The no-focus key-route workloads: name and the key homes named.
const KEY_ROUTE_UNFOCUSED: &[(&str, UnfocusedHomes)] = &[
    ("core/key_route_unfocused", UnfocusedHomes::None),
    ("core/key_route_unfocused_home", UnfocusedHomes::One),
    (
        "core/key_route_unfocused_homes_4",
        UnfocusedHomes::FourOldestHears,
    ),
    (
        "core/key_route_unfocused_stale_4",
        UnfocusedHomes::FourStale,
    ),
];

/// The reconcile workloads: all children equal, one unequal, one moved
/// up, one moved down.
const RECONCILE: &[&str] = &[
    "core/reconcile_10k_equal",
    "core/reconcile_10k_one",
    "core/reconcile_10k_move",
    "core/reconcile_10k_move_down",
];
/// The reconcile workloads' children.
const SIBLINGS: usize = 10_000;

/// The paint workloads: name and what a frame changes.
const PAINTS: &[(&str, PaintKind)] = &[
    ("core/paint_tick", PaintKind::Tick),
    ("core/paint_equal", PaintKind::Equal),
    ("core/paint_full", PaintKind::Full),
    ("core/paint_tick_full", PaintKind::TickFull),
];

/// The fresh window's FULL frames: name and which frame.
const FRESH: &[(&str, FreshKind)] = &[
    ("core/paint_first_full", FreshKind::First),
    ("core/paint_second_full", FreshKind::Second),
];
/// [`FRESH`]'s unmeasured and measured frames: each makes a window.
const FRESH_WARMUP: u64 = 60;
const FRESH_FRAMES: u64 = 240;

/// The Paint wake workloads: name and what the window holds.
const WAKES: &[(&str, PaintWakeKind)] = &[
    ("core/paint_wake_frame", PaintWakeKind::Frame),
    ("core/paint_wake_128", PaintWakeKind::Many),
    ("core/paint_wake_sparse", PaintWakeKind::Sparse),
    ("core/paint_wake_scroll", PaintWakeKind::Scroll),
    (
        "core/paint_wake_scroll_pending",
        PaintWakeKind::ScrollPending,
    ),
    ("core/paint_scroll", PaintWakeKind::ScrollPlain),
    (
        "core/paint_wake_scroll_outside",
        PaintWakeKind::ScrollOutside,
    ),
    (
        "core/paint_wake_resize_pending",
        PaintWakeKind::ResizePending,
    ),
    ("core/paint_wake_move_all", PaintWakeKind::MoveAll),
];

/// The numeric-table workloads: name and arm.
const CHAINS: &[(&str, ChainTickArm)] = &[
    ("core/chain_tick_pct10", ChainTickArm::Pct10),
    ("core/chain_tick_pct100", ChainTickArm::Pct100),
    ("core/chain_tick_sub", ChainTickArm::SubPrecision),
];

/// The numeric-table cells as money in a locale's figures.
const CHAIN_LOCALE: &str = "core/chain_tick_locale";

/// The formatter's, the equal palette write's, the caret stops' and the
/// hidden one-shots' workloads.
const NUM_FORMAT: &str = "core/num_format";
const PALETTE_EQUAL: &str = "core/palette_equal";
const CARET_STOPS: &str = "core/caret_stops";
const ONESHOT_HIDDEN: &str = "core/oneshot_hidden_64";

/// The loops' workloads (F-631).
const LOOPS: &[(&str, LoopOutsideKind)] = &[
    ("core/loop_scroll_outside", LoopOutsideKind::Scroll),
    ("core/loop_move_outside", LoopOutsideKind::Move),
    ("core/loop_toggle", LoopOutsideKind::Toggle),
    ("core/loop_move_all", LoopOutsideKind::MoveAll),
];

/// The workloads, in report order.
///
/// Every workload table in `ab` is a slice, not a counted array: two
/// branches that each add a row then merge with no length to keep in
/// step.
pub const NAMES: &[&str] = &[
    "core/cell_store",
    "core/cell_store_equal",
    ROWS[0].0,
    ROWS[1].0,
    ROWS[2].0,
    ROWS[3].0,
    ROWS[4].0,
    ROWS[5].0,
    LAYOUT[0].0,
    LAYOUT[1].0,
    LAYOUT[2].0,
    BOXED,
    GRID,
    TEXT[0].0,
    TEXT[1].0,
    TEXT[2].0,
    TEXT_MADE[0].0,
    TEXT_MADE[1].0,
    TEXT_MADE[2].0,
    TEXT_DECORATED,
    TEXT_PAINT,
    TEXT_MADE[3].0,
    TEXT_MADE[4].0,
    NUMERIC_DECORATED[0].0,
    NUMERIC_DECORATED[1].0,
    ICONS,
    HITS[0],
    HITS[1],
    HITS[2],
    HITS[3],
    FOCUS,
    FOCUS_TABS,
    FOCUS_SCOPES,
    FOCUS_SCOPES_UNMARKED,
    KEY_ROUTE,
    KEY_ROUTE_TYPING,
    KEY_ROUTE_BOTH,
    KEY_ROUTE_DEADLINE,
    KEY_ROUTE_UNFOCUSED[0].0,
    KEY_ROUTE_UNFOCUSED[1].0,
    KEY_ROUTE_UNFOCUSED[2].0,
    KEY_ROUTE_UNFOCUSED[3].0,
    RECONCILE[0],
    RECONCILE[1],
    RECONCILE[2],
    RECONCILE[3],
    PAINTS[0].0,
    PAINTS[1].0,
    PAINTS[2].0,
    PAINTS[3].0,
    FRESH[0].0,
    FRESH[1].0,
    WAKES[0].0,
    WAKES[1].0,
    WAKES[2].0,
    WAKES[3].0,
    WAKES[4].0,
    WAKES[5].0,
    WAKES[6].0,
    WAKES[7].0,
    WAKES[8].0,
    CHAINS[0].0,
    CHAINS[1].0,
    CHAINS[2].0,
    CHAIN_LOCALE,
    NUM_FORMAT,
    PALETTE_EQUAL,
    CARET_STOPS,
    ONESHOT_HIDDEN,
    LOOPS[0].0,
    LOOPS[1].0,
    LOOPS[2].0,
    LOOPS[3].0,
];

/// The decorated text rows: the shaped one, its undecorated twin
/// `core/layout_text_paint_1k` and the numeric ones, by `name`; `None` for
/// any other.
fn decorated(name: &str, advisory: bool) -> Option<WorkloadRun> {
    if name == TEXT_DECORATED || name == TEXT_PAINT {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut load = if name == TEXT_DECORATED {
            DecoratedTextLoad::new(fonts)
        } else {
            DecoratedTextLoad::plain(fonts)
        };
        return Some(measure(name, advisory, |k| {
            black_box(load.frame(k));
        }));
    }
    let &(_, scale) = NUMERIC_DECORATED.iter().find(|row| row.0 == name)?;
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let mut load = NumericDecoratedLoad::new(fonts, scale);
    Some(measure(name, advisory, |k| {
        black_box(load.frame(k));
    }))
}

/// [`ICONS`]'s run.
fn icons(name: &str, advisory: bool) -> WorkloadRun {
    let fonts = FontLibrary::builder()
        .system_fonts(kui_text::SystemFonts::None)
        .font_data(kui_text::testing::PLEX_SANS)
        .default_family(kui_text::testing::PLEX_SANS_FAMILY)
        .icon_sets(&[&kui_text::testing::TEST_ICONS])
        .build();
    let mut load = IconLoad::new(Arc::new(fonts), CatalogId::TEST);
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
#[allow(
    clippy::too_many_lines,
    reason = "one arm per workload row, in report order"
)]
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    if name == NAMES[0] {
        return cell_store(name, advisory);
    }
    if name == NAMES[1] {
        return cell_store_equal(name, advisory);
    }
    if let Some(&(_, step)) = LAYOUT.iter().find(|workload| workload.0 == name) {
        return layout(name, advisory, step);
    }
    if name == BOXED {
        return boxed(name, advisory);
    }
    if name == GRID {
        return grid(name, advisory);
    }
    if let Some(&(_, step)) = TEXT.iter().find(|workload| workload.0 == name) {
        return text(name, advisory, step);
    }
    if let Some(&(_, make, fonts)) = TEXT_MADE.iter().find(|workload| workload.0 == name) {
        return text_made(name, advisory, make, fonts);
    }
    if let Some(run) = decorated(name, advisory) {
        return run;
    }
    if name == ICONS {
        return icons(name, advisory);
    }
    if HITS.contains(&name) {
        return hits(name, advisory);
    }
    if name == FOCUS {
        let mut load = FocusLoad::focus_1k();
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if name == FOCUS_TABS {
        let mut load = FocusTabsLoad::focus_tabs_1k();
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if name == FOCUS_SCOPES || name == FOCUS_SCOPES_UNMARKED {
        let mut load = if name == FOCUS_SCOPES {
            FocusScopesLoad::focus_scopes_1k()
        } else {
            FocusScopesLoad::unmarked()
        };
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if let Some(run) = key_route(name, advisory) {
        return run;
    }
    if name == RECONCILE[0] {
        let mut load = ReconcileLoad::new(SIBLINGS);
        return measure(name, advisory, |_| {
            black_box(load.frame_equal());
        });
    }
    if name == RECONCILE[1] {
        let mut load = ReconcileLoad::new(SIBLINGS);
        return measure(name, advisory, |k| {
            black_box(load.frame_one(k));
        });
    }
    if name == RECONCILE[2] {
        let mut load = ReconcileLoad::new(SIBLINGS);
        return measure(name, advisory, |k| {
            black_box(load.frame_move(k));
        });
    }
    if name == RECONCILE[3] {
        let mut load = ReconcileLoad::new(SIBLINGS);
        return measure(name, advisory, |k| {
            black_box(load.frame_move_down(k));
        });
    }
    if let Some(&(_, kind)) = PAINTS.iter().find(|workload| workload.0 == name) {
        return paint(name, advisory, kind);
    }
    if let Some(&(_, kind)) = FRESH.iter().find(|workload| workload.0 == name) {
        return fresh(name, advisory, kind);
    }
    if let Some(&(_, kind)) = WAKES.iter().find(|workload| workload.0 == name) {
        let mut load = PaintWakeLoad::new(kind);
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if let Some(&(_, arm)) = CHAINS.iter().find(|workload| workload.0 == name) {
        let mut load = ChainTickLoad::new(arm, Arc::new(kui_text::testing::plex_sans()));
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if name == CHAIN_LOCALE {
        let locale = Arc::new(Locale::from_raw(&fixture("en_DE").raw).0);
        let mut load = ChainFigureLoad::new(locale, Arc::new(kui_text::testing::plex_sans()));
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if name == NUM_FORMAT {
        let mut load = NumFormatLoad::new();
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if name == PALETTE_EQUAL {
        let mut load = PaletteLoad::new();
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if name == CARET_STOPS {
        let mut load = CaretLoad::new(&kui_text::testing::plex_sans());
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if name == ONESHOT_HIDDEN {
        let mut load = HiddenOneshotLoad::new();
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    if let Some(&(_, kind)) = LOOPS.iter().find(|workload| workload.0 == name) {
        let mut load = LoopOutsideLoad::new(kind);
        return measure(name, advisory, |k| {
            black_box(load.frame(k));
        });
    }
    let &(_, cells, stored) = ROWS
        .iter()
        .find(|workload| workload.0 == name)
        .unwrap_or_else(|| panic!("no core workload is named {name}"));
    rows(name, advisory, cells, stored)
}

/// The key routing rows ([`KEY_ROUTE`], [`KEY_ROUTE_TYPING`],
/// [`KEY_ROUTE_BOTH`], [`KEY_ROUTE_DEADLINE`] and
/// [`KEY_ROUTE_UNFOCUSED`]); `None` for any other name.
fn key_route(name: &str, advisory: bool) -> Option<WorkloadRun> {
    if let Some(&(_, which)) = KEY_ROUTE_UNFOCUSED.iter().find(|row| row.0 == name) {
        let mut load = KeyRouteUnfocusedLoad::new(which);
        return Some(measure(name, advisory, |k| {
            black_box(load.frame(k));
        }));
    }
    if name == KEY_ROUTE {
        let mut load = KeyRouteLoad::new();
        return Some(measure(name, advisory, |k| {
            black_box(load.frame(k));
        }));
    }
    if name == KEY_ROUTE_DEADLINE {
        let mut load = KeyRouteDeadlineLoad::new();
        return Some(measure(name, advisory, |k| {
            black_box(load.frame(k));
        }));
    }
    let mut load = match name {
        KEY_ROUTE_TYPING => KeyRouteHotkeysLoad::typing(),
        KEY_ROUTE_BOTH => KeyRouteHotkeysLoad::both(),
        _ => return None,
    };
    Some(measure(name, advisory, |k| {
        black_box(load.frame(k));
    }))
}

fn cell_store(name: &str, advisory: bool) -> WorkloadRun {
    let mut load = CellStore::new();
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

fn cell_store_equal(name: &str, advisory: bool) -> WorkloadRun {
    let mut load = CellStoreEqual::new();
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// A `core/rows_*` workload: `cells` cells, `stored` of each kind stored
/// a frame.
fn rows(name: &str, advisory: bool, cells: usize, stored: usize) -> WorkloadRun {
    let mut load = RowsLoad::new(cells, stored);
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// A `core/layout_*` workload: `step` each frame. `Resize100k` sweeps 100,002
/// nodes (4.8 MB `Entry` column) per frame so it runs 60 frames after 20.
fn layout(name: &str, advisory: bool, step: LayoutStep) -> WorkloadRun {
    let mut load = LayoutLoad::new(step);
    let (warmup, frames) = match step {
        LayoutStep::Resize100k => (20, 60),
        LayoutStep::Leaf | LayoutStep::Resize => (WARMUP, FRAMES),
    };
    measure_for(name, advisory, warmup, frames, |k| {
        black_box(load.frame(k));
    })
}

/// `core/layout_boxed_1k`.
fn boxed(name: &str, advisory: bool) -> WorkloadRun {
    let mut load = BoxedLoad::new();
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// `core/layout_grid_auto_1k`.
fn grid(name: &str, advisory: bool) -> WorkloadRun {
    let mut load = GridLoad::new();
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// A `core/layout_text_*` workload: `step` each frame, with IBM Plex Sans
/// alone (no host font), so it shapes the same on every machine. The
/// resize variant measures 240 frames after 60, since each frame shapes
/// its ten notes.
fn text(name: &str, advisory: bool, step: TextStep) -> WorkloadRun {
    let mut load = TextLoad::new(step, Arc::new(kui_text::testing::plex_sans()));
    let (warmup, frames) = match step {
        TextStep::Tick | TextStep::ResizeSeen => (WARMUP, FRAMES),
        TextStep::Resize => (60, 240),
    };
    measure_for(name, advisory, warmup, frames, |k| {
        black_box(load.frame(k));
    })
}

/// A [`TEXT_MADE`] row: `core/layout_text_resize_cut_1k` and
/// `core/layout_text_resize_cut_jump_1k` (the resize with each note on one
/// line), `core/layout_text_resize_bold_1k` (the resize with each note
/// bold), `core/layout_text_tofu_resize_1k` and
/// `core/layout_text_tofu_basic_resize_1k` (the resize with each note
/// holding characters the fonts lack): `make`'s window over `fonts`, 240
/// frames after 60, since its frames shape notes.
fn text_made(name: &str, advisory: bool, make: MakeText, fonts: Fonts) -> WorkloadRun {
    let mut load = make(Arc::new(fonts()));
    measure_for(name, advisory, 60, 240, |k| {
        black_box(load.frame(k));
    })
}

/// A `core/paint_*` workload: the desk's frames of `kind`.
fn paint(name: &str, advisory: bool, kind: PaintKind) -> WorkloadRun {
    let mut load = PaintLoad::new(kind);
    measure(name, advisory, |k| {
        black_box(load.frame(k));
    })
}

/// A [`FRESH`] workload: each frame a fresh window's FULL frame of
/// `kind`, measured alone. The window is made (and its first frame run,
/// for the second) before its interval opens, and dropped by the next
/// one's making, so neither is measured.
fn fresh(name: &str, advisory: bool, kind: FreshKind) -> WorkloadRun {
    let mut load = FreshPaintLoad::new(kind);
    for _ in 0..FRESH_WARMUP {
        load.prepare();
        black_box(load.frame());
    }
    let mut tally = Tally::default();
    for _ in 0..FRESH_FRAMES {
        load.prepare();
        let before = Mark::start();
        black_box(load.frame());
        let after = Mark::end();
        tally.add(before, after, 1, 1);
    }
    tally.into_run(name.to_owned(), advisory)
}

/// A `core/` hit-test workload (one of [`HITS`]).
fn hits(name: &str, advisory: bool) -> WorkloadRun {
    let mut load = match name {
        "core/pointer_1k" => HitLoad::pointer_1k(),
        "core/hit_100k" => HitLoad::hit_100k(false),
        "core/hit_10k_move" => HitLoad::hit_10k_move(),
        _ => HitLoad::hit_100k(true),
    };
    let (warmup, frames) = if name == HITS[2] {
        (60, 240)
    } else {
        (WARMUP, FRAMES)
    };
    measure_for(name, advisory, warmup, frames, |k| {
        black_box(load.frame(k));
    })
}

/// Warm up, then count [`FRAMES`] frames over one interval (the
/// `widgets/` workloads' too).
pub(super) fn measure(name: &str, advisory: bool, frame: impl FnMut(u64)) -> WorkloadRun {
    measure_for(name, advisory, WARMUP, FRAMES, frame)
}

/// Warm up for `warmup` frames, then count `frames` over one interval.
pub(super) fn measure_for(
    name: &str,
    advisory: bool,
    warmup: u64,
    frames: u64,
    mut frame: impl FnMut(u64),
) -> WorkloadRun {
    for k in 0..warmup {
        frame(k);
    }
    let before = Mark::start();
    for k in warmup..warmup + frames {
        frame(k);
    }
    let after = Mark::end();
    let mut tally = Tally::default();
    tally.add(before, after, frames, frames);
    tally.into_run(name.to_owned(), advisory)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        CHAIN_LOCALE, CHAINS, FRESH, HITS, ICONS, LAYOUT, LOOPS, NAMES, NUMERIC_DECORATED, PAINTS,
        RECONCILE, ROWS, TEXT, TEXT_BOLD, TEXT_CUT, TEXT_CUT_JUMP, TEXT_DECORATED, TEXT_MADE,
        TEXT_PAINT, WAKES,
    };

    /// Every row of every workload table is listed in [`NAMES`] exactly
    /// once: an unlisted row builds but never runs, so it is never gated.
    #[test]
    fn every_table_row_is_listed_once() {
        let rows = (ROWS.iter().map(|row| row.0))
            .chain(LAYOUT.iter().map(|row| row.0))
            .chain(TEXT.iter().map(|row| row.0))
            .chain(TEXT_MADE.iter().map(|row| row.0))
            .chain([TEXT_DECORATED, TEXT_PAINT, ICONS])
            .chain(NUMERIC_DECORATED.iter().map(|row| row.0))
            .chain(HITS.iter().copied())
            .chain(RECONCILE.iter().copied())
            .chain(PAINTS.iter().map(|row| row.0))
            .chain(FRESH.iter().map(|row| row.0))
            .chain(WAKES.iter().map(|row| row.0))
            .chain(CHAINS.iter().map(|row| row.0))
            .chain([CHAIN_LOCALE])
            .chain(LOOPS.iter().map(|row| row.0));
        for name in rows {
            let listed = NAMES.iter().filter(|&&listed| listed == name).count();
            assert_eq!(listed, 1, "{name} is listed {listed} times in NAMES");
        }
    }

    /// Each of these resizes' names runs its own window: the cut and bold
    /// rows step one device pixel a frame and the jump row 397, so their
    /// first frame after the window's own reads 801, 1,197 and 801 pixels
    /// wide.
    #[test]
    fn each_shaping_resize_runs_its_own_window() {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut widths = Vec::new();
        for &(name, make, _) in &TEXT_MADE[..3] {
            assert!(NAMES.contains(&name), "{name} is listed");
            let mut load = make(Arc::clone(&fonts));
            load.frame(1);
            widths.push((name, load.phases().viewport().width));
        }
        assert_eq!(
            widths,
            [
                (TEXT_CUT, 801.0),
                (TEXT_CUT_JUMP, 1_197.0),
                (TEXT_BOLD, 801.0)
            ]
        );
    }

    /// `core/layout_boxed_1k`: 1,000 leaves with node-level `BoxProps::width(120)`
    /// execute fewer instructions per frame than 1,000 `SizedBox` + leaf pairs.
    #[test]
    fn boxed_1k_uses_fewer_instructions_than_sized_box_wrappers() {
        use std::hint::black_box;

        use kui_core::ab::BoxedLoad;
        use kui_counters::cpu::CpuReading;

        const WARM: u64 = 60;
        const MEASURED: u64 = 240;

        let mut boxed = BoxedLoad::new();
        for k in 0..WARM {
            black_box(boxed.frame(k));
        }
        let b0 = CpuReading::start();
        for k in WARM..WARM + MEASURED {
            black_box(boxed.frame(k));
        }
        let b_instr = CpuReading::end().since(b0).thread_instructions;

        let mut wrapped = BoxedLoad::wrapped();
        for k in 0..WARM {
            black_box(wrapped.frame(k));
        }
        let w0 = CpuReading::start();
        for k in WARM..WARM + MEASURED {
            black_box(wrapped.frame(k));
        }
        let w_instr = CpuReading::end().since(w0).thread_instructions;

        eprintln!(
            "core/layout_boxed_1k vs SizedBox wrappers ({MEASURED} frames): \
             boxed={}/f, wrapped={}/f ({:+.2}%)",
            b_instr / MEASURED,
            w_instr / MEASURED,
            (b_instr as f64 / w_instr as f64 - 1.0) * 100.0
        );
        assert!(
            b_instr < w_instr,
            "BoxProps ({b_instr}) must use fewer instructions than SizedBox wrappers ({w_instr})"
        );
    }
}
