//! The renderer's workloads (`kui-render-bench ab`), and the tool that
//! lists them after the host's ([`super::host`]).
//!
//! Each is a scene of this crate drawn into kui-render's retained target on
//! the GPU, headless, with no window and no frame loop: the grids ticking
//! (100 single-record rewrites a frame), the 145,000-quad grid churning (1 %
//! of its segments change size class a frame: its draw list patched in
//! place), the same with one quad held a gradient (moved every 16 frames:
//! the patch's pieces followed most frames) and with a gradient roaming
//! over it (a class flip each way a frame: the quad split's patch), and
//! the 2,000-row list scrolling (its encode with cached layers), resizing
//! (every footprint and layer computed again), moving a crosshair and
//! reshaping one row (layered from what changed), and the
//! same list with flush rows resizing (its exact runs layered
//! apart); then the two grid ticks again, drawn with `render` (only what
//! changed since the last picture) where the others use `render_full`,
//! and the list recolouring one row on screen a frame with `render`, whose
//! every frame is drawn in its damaged rects (the grid ticks' mostly are
//! not: their 100 scattered rewrites cover most of the target); then the
//! 2,000 glyph labels ticking (200 labels rewritten a frame), on the root
//! row and on a turned one, and the same labels with a quad under each
//! glyph, the kinds stacked in turn (a pass that switches between them),
//! and with every tenth label's first glyph an RGBA raster (its runs on
//! the colour glyph pipeline, and the plain ones beside them);
//! then 1,000 keys switching feel each frame (`render/feel_switch_1k`: the
//! window's phases record about 3,000 quads in 1,000 segments, which the
//! renderer applies and draws); then 1,000 and 10,000 labelled keys in a
//! scroll port, a pointer hovering the next key each frame or pressing it
//! (`render/key_{hover,press}_{1k,10k}`, F-580: each frame a key's ease
//! starts and another's settles, a hover's cross-fade adding or dropping a
//! label run and a press moving a key's runs to its press row, either of
//! which makes the store re-layer the window; drawn with `render`, each
//! frame in its damaged rects), and the 1,000-key hover's frame drawn whole
//! after three drawn in their damaged rects
//! (`render/key_hover_whole_after_rects_1k`, F-771: the first frame drawn
//! whole after frames drawn in rects); then the two floors (F-320): an empty
//! scene drawn whole, a frame's fixed cost, and the composite alone onto
//! a drawable, nothing drawn into the target. Both are mostly wgpu's, so
//! a wgpu or vendored-patch bump shows its cost on their rows. Then the
//! overlay band: a band-only tick (`render/band_tick`, waited and busy),
//! an open 40-row menu's hover step (`render/band_menu_40`: the window's
//! highlight step, the band redrawn in the composite),
//! and 64 live emitters ticking 60 times (`fx/burst_64`: the emitter
//! schedule's steady tick, its time uniform and 64 emitter draws in the
//! composite).
//!
//! The grid workloads moved here from kui-ab with their names, frame counts
//! and readings, so they outlive the old core. The host's and the state
//! model's workloads ([`cells`]), the widgets' ([`widgets`]) and the
//! table's ([`table`]) run first, in a process that has not opened the GPU
//! yet, so no Metal thread runs beside them.

use kui_counters::cpu::CpuReading;
use kui_render::{DeviceOptions, DeviceShared};

use super::compare::{Ceiling, WorkloadRun};
use super::measure::{Mark, Tally};
use super::{Tool, cells, chart, data, host, plant, table, widgets};
use crate::acceptance::{Drawn, SceneRun};
use crate::scenes::MakeGrid;
use crate::scenes::composite::{BandFigure, BandTick, BurstTick, CompositeOnly};
use crate::scenes::empty::EmptyScene;
use crate::scenes::glyphs::{EmojiLabels, GlyphLabels, GlyphStyle, MixedLabels};
use crate::scenes::keys::{KeyScene, KeyStep};
use crate::scenes::lines::LineGrid;
use crate::scenes::list::{ListScene, ListSize, ListStyle};
use crate::scenes::menu::BandMenu;
use crate::scenes::quads::{GridSize, Phase, QuadGrid, QuadStyle};
use crate::scenes::rows::{RowsScene, RowsSize};
use crate::scenes::widgets::{FeelSwitch, ScrollKeys};

/// Unmeasured frames before the measured ones.
const WARMUP: u64 = 60;
/// Measured frames.
const FRAMES: u64 = 240;
/// Measured ticks of [`FX_BURST_64`].
const FX_FRAMES: u64 = 60;
/// Unmeasured frames before each measured one of a workload drawn
/// [`Drawn::WholeAfterRects`]: one that redraws whole, then three in their
/// damaged rects.
const LEAD: u64 = 4;

/// The workloads: a name, its scene, the phase each frame runs, and how
/// its frames are drawn (`render_full`, or `render`).
const RUNS: &[(&str, MakeGrid, Phase, Drawn)] = &[
    (
        "render/rrect_tick",
        || Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded)),
        Phase::Tick,
        Drawn::Whole,
    ),
    (
        "render/lines_tick",
        || Box::new(LineGrid::new()),
        Phase::Tick,
        Drawn::Whole,
    ),
    (
        "render/quads_145k_churn",
        || Box::new(QuadGrid::new(GridSize::K145)),
        Phase::Churn,
        Drawn::Whole,
    ),
    (
        "render/quads_145k_churn_held",
        || Box::new(QuadGrid::new(GridSize::K145)),
        Phase::ChurnHeld,
        Drawn::Whole,
    ),
    (
        "render/quads_145k_class_flip",
        || Box::new(QuadGrid::new(GridSize::K145)),
        Phase::ClassFlip,
        Drawn::Whole,
    ),
    (
        "render/list_2k_scroll",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::FullScroll,
        Drawn::Whole,
    ),
    (
        "render/list_2k_resize",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::Resize,
        Drawn::Whole,
    ),
    (
        "render/list_2k_move",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::Move,
        Drawn::Whole,
    ),
    (
        "render/list_2k_reshape",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::Reshape,
        Drawn::Whole,
    ),
    (
        "render/list_flush_2k_resize",
        || Box::new(ListScene::with_style(ListSize::Rows2k, ListStyle::FLUSH[0])),
        Phase::Resize,
        Drawn::Whole,
    ),
    (
        "render/rrect_damaged_tick",
        || Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded)),
        Phase::Tick,
        Drawn::Damaged,
    ),
    (
        "render/lines_damaged_tick",
        || Box::new(LineGrid::new()),
        Phase::Tick,
        Drawn::Damaged,
    ),
    (
        "render/list_2k_damaged_row",
        || Box::new(ListScene::new(ListSize::Rows2k)),
        Phase::TickRow,
        Drawn::InRects,
    ),
    (
        "render/glyphs_tick",
        || Box::new(GlyphLabels::new(GlyphStyle::Glyphs)),
        Phase::Tick,
        Drawn::Whole,
    ),
    (
        "render/glyphs_turned_tick",
        || Box::new(GlyphLabels::new(GlyphStyle::TurnedGlyphs)),
        Phase::Tick,
        Drawn::Whole,
    ),
    (
        "render/mixed_quads_glyphs_tick",
        || Box::new(MixedLabels::new()),
        Phase::Tick,
        Drawn::Whole,
    ),
    (
        "render/glyphs_emoji_tick",
        || Box::new(EmojiLabels::new()),
        Phase::Tick,
        Drawn::Whole,
    ),
    (
        "render/feel_switch_1k",
        || Box::new(FeelSwitch::new()),
        Phase::Tick,
        Drawn::Whole,
    ),
    (
        "render/scroll_keys_100",
        || Box::new(ScrollKeys::new(100)),
        Phase::Tick,
        Drawn::Damaged,
    ),
    (
        "render/scroll_keys_1k",
        || Box::new(ScrollKeys::new(1_000)),
        Phase::Tick,
        Drawn::Damaged,
    ),
    (
        "render/key_hover_1k",
        || Box::new(KeyScene::new(KeyStep::Hover, 1_000)),
        Phase::Tick,
        Drawn::InRects,
    ),
    (
        "render/key_hover_10k",
        || Box::new(KeyScene::new(KeyStep::Hover, 10_000)),
        Phase::Tick,
        Drawn::InRects,
    ),
    (
        "render/key_press_1k",
        || Box::new(KeyScene::new(KeyStep::Press, 1_000)),
        Phase::Tick,
        Drawn::InRects,
    ),
    (
        "render/key_press_10k",
        || Box::new(KeyScene::new(KeyStep::Press, 10_000)),
        Phase::Tick,
        Drawn::InRects,
    ),
    (
        "render/key_hover_whole_after_rects_1k",
        || Box::new(KeyScene::new(KeyStep::Hover, 1_000)),
        Phase::Tick,
        Drawn::WholeAfterRects,
    ),
    (
        "render/empty_full",
        || Box::new(EmptyScene::new()),
        Phase::Static,
        Drawn::Whole,
    ),
    (
        "render/rows_1k_scroll_1",
        || Box::new(RowsScene::new(RowsSize::K1)),
        Phase::RowScroll1,
        Drawn::InRects,
    ),
    (
        "render/rows_1k_scroll_subpx",
        || Box::new(RowsScene::new(RowsSize::K1)),
        Phase::RowScrollSubpx,
        Drawn::Identical,
    ),
    (
        "render/rows_1k_pan_pane",
        || Box::new(RowsScene::new(RowsSize::K1)),
        Phase::RowPanPane,
        Drawn::InRects,
    ),
    (
        "render/rows_1k_whole",
        || Box::new(RowsScene::new(RowsSize::K1)),
        Phase::RowWhole,
        Drawn::Whole,
    ),
    (
        "render/rows_4k_scroll_1",
        || Box::new(RowsScene::new(RowsSize::K4)),
        Phase::RowScroll1,
        Drawn::InRects,
    ),
    (
        "render/rows_4k_scroll_subpx",
        || Box::new(RowsScene::new(RowsSize::K4)),
        Phase::RowScrollSubpx,
        Drawn::Identical,
    ),
    (
        "render/rows_4k_pan_pane",
        || Box::new(RowsScene::new(RowsSize::K4)),
        Phase::RowPanPane,
        Drawn::InRects,
    ),
    (
        "render/rows_4k_whole",
        || Box::new(RowsScene::new(RowsSize::K4)),
        Phase::RowWhole,
        Drawn::Whole,
    ),
];

/// The composite alone ([`CompositeOnly`]), after [`RUNS`].
const COMPOSITE_ONLY: &str = "render/composite_only";
/// The same under a modal's dim of 0.4 ([`CompositeOnly::dimmed`]).
const COMPOSITE_DIM: &str = "render/composite_dim";
/// Overlay-band tick ([`BandTick`]): band rewrite + row move + composite (idle queue).
const BAND_TICK: &str = "render/band_tick";
/// Back-to-back overlay-band tick without waiting between frames (exercises the
/// staged upload path under in-flight composite submissions, `R4-4a N6`).
const BAND_TICK_BUSY: &str = "render/band_tick_busy";
/// [`BAND_TICK`] with a spinner's eight lines in the quad's place
/// ([`BandFigure::Spokes`]): what a turning spinner costs the renderer.
const SPINNER_TICK: &str = "render/spinner_tick";
/// An open 40-row menu's hover step in the overlay band ([`BandMenu`],
/// design 1.4 M2's renderer half).
const BAND_MENU_40: &str = "render/band_menu_40";
/// 64 live overlay-band emitters ticking ([`BurstTick`], R4-4ab M9).
const FX_BURST_64: &str = "fx/burst_64";

/// The renderer's absolute budgets (the ceiling rule).
///
/// Frame-thread instructions per frame in the release build the check
/// measures. `render/band_menu_40` holds design 1.4 M2: at most 200,000
/// (`render/band_tick`'s 140,614 and room for about ten draws); it read
/// 166,222 (2026-12-16), 16.9 % under. `chart/hover_bars` holds charts
/// design 1.14 §9.2, ruled again from its first reading: at most 100,000 a
/// hover frame, the reading (about 76,100, 2026-12-18) with a quarter added,
/// rounded up to 5,000 (the design registered 150,000 before any reading).
/// A change that must cross a budget raises it here in the same PR (the A/B
/// check notes, "The rules").
pub const CEILINGS: &[Ceiling] = &[
    Ceiling {
        workload: BAND_MENU_40,
        bar: 200_000.0,
        source: "design 1.4 M2",
    },
    Ceiling {
        workload: super::chart::HOVER,
        bar: 100_000.0,
        source: "charts design 1.14 §9.2",
    },
];

/// `kui-render-bench ab`.
pub const TOOL: Tool = Tool {
    name: "kui-render-bench ab",
    run_args: &["ab", "run"],
    names,
    advisory: &[
        (
            "core/layout_text_resize_1k",
            "its ten shapes a frame are about 90 % of it, and allocate; \
             core/layout_text_resize_seen_1k gates kui-core's share",
        ),
        (
            "core/layout_text_resize_cut_1k",
            "its ellipsis cuts are most of it, and allocate; \
             perfcheck holds its allocations",
        ),
        (
            "core/layout_text_resize_cut_jump_1k",
            "its ten ellipsis cuts a frame are most of it, and allocate; \
             perfcheck holds its allocations",
        ),
        (
            "core/layout_text_resize_bold_1k",
            "its ten shapes a frame are most of it, and allocate; \
             perfcheck holds its allocations",
        ),
        (
            "core/layout_text_tofu_resize_1k",
            "its ten shapes a frame walk the host's fallback faces, which differ \
             by machine; perfcheck holds its allocations",
        ),
        (
            "core/layout_text_tofu_basic_resize_1k",
            "its ten shapes a frame walk the host's fallback faces, which differ \
             by machine; perfcheck holds its allocations",
        ),
        (
            "render/band_tick_busy",
            "back to back, its staging ring waits on the GPU and its polls, \
             staged writes and submits do the work of whichever earlier \
             submissions completed (F-867); render/band_tick gates the in-place \
             route of the same scene",
        ),
        (
            "table/thumb_drag_text_100k",
            "its text columns shape names never shown on most frames, which \
             allocates until kui-text's shape cache follows (design 1.5 \
             §10); table/thumb_drag_100k_30x20 gates the table's share",
        ),
        (
            "table/resize_drag_text_100k",
            "each frame cuts the names in view at a width never seen and shapes \
             each cut, which allocates (a name that fits keeps its shape); \
             table/resize_drag_100k gates the table's share",
        ),
        (
            "table/sorted_ticks_300_cursor",
            "table/sorted_ticks_300 on a source that keeps the cursor's row in a \
             cell of its own; the difference between the two is that cell's \
             standing cost, while no drained row is the cursor's",
        ),
        (
            "table/sorted_ticks_300_cursor_ticking",
            "table/sorted_ticks_300_cursor with the cursor on a ticking row, whose \
             slot changes and whose row is copied into its cell every frame",
        ),
        (
            "table/pinned_crossing_pair",
            "priced, not gated: each step rebuilds the table twice, mounting and \
             unmounting the panes' nodes; table/hscroll_pinned and \
             table/thumb_drag_100k_30x20_pinned gate the split table's frames",
        ),
    ],
    run,
};

fn names() -> Vec<String> {
    host::NAMES
        .iter()
        .chain(cells::NAMES)
        .chain(widgets::NAMES)
        .chain(table::NAMES)
        .chain(data::NAMES)
        .chain(chart::NAMES)
        .copied()
        .chain(RUNS.iter().map(|(name, _, _, _)| *name))
        .chain([
            COMPOSITE_ONLY,
            COMPOSITE_DIM,
            BAND_TICK,
            BAND_TICK_BUSY,
            SPINNER_TICK,
            BAND_MENU_40,
            FX_BURST_64,
        ])
        .map(str::to_owned)
        .collect()
}

/// Whether a workload `name` is wanted by `selectors` (name prefixes; all
/// when empty).
fn selects(selectors: &[String], name: &str) -> bool {
    selectors.is_empty() || selectors.iter().any(|s| name.starts_with(s.as_str()))
}

fn run(selectors: &[String]) -> Vec<WorkloadRun> {
    let host = host::NAMES
        .iter()
        .copied()
        .filter(|name| selects(selectors, name))
        .map(|name| host::run_one(name, TOOL.is_advisory(name)));
    let cells = cells::NAMES
        .iter()
        .copied()
        .filter(|name| selects(selectors, name))
        .map(|name| cells::run_one(name, TOOL.is_advisory(name)));
    let widgets = widgets::NAMES
        .iter()
        .copied()
        .filter(|name| selects(selectors, name))
        .map(|name| widgets::run_one(name, TOOL.is_advisory(name)));
    let table = table::NAMES
        .iter()
        .copied()
        .filter(|name| selects(selectors, name))
        .map(|name| table::run_one(name, TOOL.is_advisory(name)));
    let data = data::NAMES
        .iter()
        .copied()
        .filter(|name| selects(selectors, name))
        .map(|name| data::run_one(name, TOOL.is_advisory(name)));
    let render = RUNS
        .iter()
        .copied()
        .filter(|(name, _, _, _)| selects(selectors, name))
        .map(|(name, grid, phase, drawn)| run_one(name, grid, phase, drawn));
    let composite = [COMPOSITE_ONLY, COMPOSITE_DIM]
        .into_iter()
        .filter(|name| selects(selectors, name))
        .map(run_composite);
    let band_tick = [
        (BAND_TICK, BandFigure::Quad, true),
        (BAND_TICK_BUSY, BandFigure::Quad, false),
        (SPINNER_TICK, BandFigure::Spokes, true),
    ]
    .into_iter()
    .filter(|(name, _, _)| selects(selectors, name))
    .map(|(name, figure, wait_between)| run_band_tick(name, figure, wait_between));
    let menu = std::iter::once(BAND_MENU_40)
        .filter(|name| selects(selectors, name))
        .map(|name| run_band_menu(name, 40));
    let fx = std::iter::once(FX_BURST_64)
        .filter(|name| selects(selectors, name))
        .map(run_burst_tick);
    host.chain(cells)
        .chain(widgets)
        .chain(table)
        .chain(data)
        .chain(
            (chart::NAMES.iter().copied())
                .filter(|name| selects(selectors, name))
                .map(|name| chart::run_one(name, TOOL.is_advisory(name))),
        )
        .chain(render)
        .chain(composite)
        .chain(band_tick)
        .chain(menu)
        .chain(fx)
        .collect()
}

/// Run one workload: a window of kui-render on its own device drawing
/// `grid`'s FULL frame, then [`WARMUP`] and [`FRAMES`] frames of `phase`
/// into its retained target, drawn as `drawn` says.
///
/// A frame is the scene recording its delta, then the renderer's
/// completion check, apply, encode and submit, all on this thread. Each
/// frame starts once the last has completed, and that wait (completion
/// checks 50 µs apart, as long as the GPU takes; F-498) is outside the
/// frame's measured interval: every write is in place and the counts
/// repeat. Metal's own threads (command-buffer completion) run beside it,
/// mostly during those waits, so one more reading spans every measured
/// frame and every wait, from before the first frame to the last frame's
/// completion: the process's count over it less the frame thread's is the
/// off-thread work, the driver's as well as the renderer's (F-192 Part C,
/// F-103).
///
/// # Panics
///
/// Without a GPU adapter: the workload cannot run. When a workload drawn
/// [`Drawn::InRects`] drew a measured frame otherwise: it measured
/// something else.
fn run_one(name: &str, grid: MakeGrid, phase: Phase, drawn: Drawn) -> WorkloadRun {
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .unwrap_or_else(|error| panic!("{error}: {name} needs a GPU adapter"));
    let mut run = SceneRun::with_grid(&shared, grid(), 0);
    let lead = if drawn == Drawn::WholeAfterRects {
        LEAD
    } else {
        0
    };
    run.set_damaged(!matches!(drawn, Drawn::Whole | Drawn::WholeAfterRects));
    // A workload drawn whole after frames drawn in rects draws those first,
    // unmeasured, each once the last has completed.
    let lead_frames = |run: &mut SceneRun| {
        if lead > 0 {
            run.set_damaged(true);
            for _ in 0..lead {
                run.frame(phase);
                run.wait();
            }
            run.set_damaged(false);
        }
    };
    // A planted regression reads the warm-up's frames (`ab-plant` only;
    // otherwise these calls are empty).
    let mut warmup = plant::Warmup::default();
    for _ in 0..WARMUP {
        run.wait();
        lead_frames(&mut run);
        let mark = warmup.start();
        run.frame(phase);
        warmup.add(mark);
    }
    let partial = run.partial_frames();
    let identical = run.identical_frames();
    let mut tally = Tally::default();
    // The warm-up's last frame completes before the span opens, and before
    // the plant measures its hand-off (the frame's completion work would read
    // as hand-off cost).
    run.wait();
    let plant = warmup.plant(FRAMES);
    let span = CpuReading::start();
    let mut built = 0;
    for frame in 0..FRAMES {
        if frame > 0 {
            run.wait();
        }
        lead_frames(&mut run);
        let before = Mark::start();
        let measured = run.frame(phase);
        plant.frame();
        let after = Mark::end();
        built += u64::from(measured.report.lists_built);
        plant.helper();
        // Every frame publishes one frame; a damaged one with nothing to
        // draw submits none, and still counts as published.
        tally.add(before, after, 1, 1);
    }
    run.wait();
    tally.span(span, CpuReading::end());
    // A helper thread stops here, outside the span.
    plant.finish();
    if drawn == Drawn::InRects {
        assert_eq!(
            run.partial_frames() - partial,
            FRAMES,
            "{name}: every measured frame is drawn in its damaged rects"
        );
    } else if drawn == Drawn::Identical {
        assert_eq!(
            run.identical_frames() - identical,
            FRAMES,
            "{name}: every measured frame is IdenticalComposite"
        );
    } else if drawn == Drawn::WholeAfterRects {
        assert_eq!(
            run.partial_frames() - partial,
            FRAMES * (lead - 1),
            "{name}: all but the first of each measured frame's lead are drawn in their damaged rects"
        );
        assert_eq!(
            built, FRAMES,
            "{name}: every measured frame builds the draw lists"
        );
    }
    tally.into_run(name.to_owned(), TOOL.is_advisory(name))
}

/// Run [`COMPOSITE_ONLY`] or [`COMPOSITE_DIM`] as [`run_one`] runs a scene: [`WARMUP`] and
/// [`FRAMES`] frames, each started once the last has completed (that wait
/// outside the measured interval), each the encoder, the composite,
/// `finish` and the submit on this thread. As in [`run_one`], one more
/// reading spans every measured frame and every wait, to the last frame's
/// completion (F-192 Part C), and a planted regression (`ab-plant` only)
/// reads the warm-up's frames.
///
/// # Panics
///
/// Without a GPU adapter, when a frame does not complete in 10 s, or on a
/// lost device. A composite on a lost device drops its calls without a
/// panic, so such a run would read as an improvement; each wait panics
/// instead ([`CompositeOnly::wait`]: a frame lost before or after its
/// submit). A loss reported after the last wait panics here, after the
/// span.
fn run_composite(name: &str) -> WorkloadRun {
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .unwrap_or_else(|error| panic!("{error}: {name} needs a GPU adapter"));
    let mut run = if name == COMPOSITE_DIM {
        CompositeOnly::dimmed(&shared, crate::scenes::composite::SCENE_DIM)
    } else {
        CompositeOnly::new(&shared)
    };
    let mut warmup = plant::Warmup::default();
    for _ in 0..WARMUP {
        run.wait();
        let mark = warmup.start();
        run.frame();
        warmup.add(mark);
    }
    let mut tally = Tally::default();
    // The warm-up's last frame completes before the span opens and before
    // the plant measures its hand-off, as in `run_one`.
    run.wait();
    let plant = warmup.plant(FRAMES);
    let span = CpuReading::start();
    for frame in 0..FRAMES {
        if frame > 0 {
            run.wait();
        }
        let before = Mark::start();
        run.frame();
        plant.frame();
        let after = Mark::end();
        plant.helper();
        tally.add(before, after, 1, 1);
    }
    run.wait();
    tally.span(span, CpuReading::end());
    plant.finish();
    assert!(
        !shared.is_lost(),
        "{name}: the device was lost: a hollow run"
    );
    tally.into_run(name.to_owned(), TOOL.is_advisory(name))
}

/// Run [`BAND_TICK`] or [`SPINNER_TICK`] (with per-frame wait, in-place
/// route), or [`BAND_TICK_BUSY`] (back-to-back without waiting, staged route
/// under in-flight band composites).
fn run_band_tick(name: &str, figure: BandFigure, wait_between: bool) -> WorkloadRun {
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .unwrap_or_else(|error| panic!("{error}: {name} needs a GPU adapter"));
    let mut run = BandTick::with_figure(&shared, figure);
    let mut warmup = plant::Warmup::default();
    for _ in 0..WARMUP {
        if wait_between {
            run.wait();
        }
        let mark = warmup.start();
        run.frame();
        warmup.add(mark);
    }
    let mut tally = Tally::default();
    run.wait();
    let plant = warmup.plant(FRAMES);
    let span = CpuReading::start();
    for frame in 0..FRAMES {
        if wait_between && frame > 0 {
            run.wait();
        }
        let before = Mark::start();
        run.frame();
        plant.frame();
        let after = Mark::end();
        plant.helper();
        tally.add(before, after, 1, 1);
    }
    run.wait();
    tally.span(span, CpuReading::end());
    plant.finish();
    assert!(
        !shared.is_lost(),
        "{name}: the device was lost: a hollow run"
    );
    tally.into_run(name.to_owned(), TOOL.is_advisory(name))
}

/// Run [`BAND_MENU_40`] as [`run_band_tick`] runs a waited band tick:
/// [`WARMUP`] and [`FRAMES`] hover steps of a menu of `count` rows, each
/// started once the last has completed (that wait outside the measured
/// interval), with one more reading spanning every measured frame and
/// wait (F-192 Part C).
///
/// # Panics
///
/// Without a GPU adapter, when a frame did other work than the hover
/// step's (see [`BandMenu::frame`]), when a frame does not complete in
/// 10 s, or on a lost device.
fn run_band_menu(name: &str, count: u32) -> WorkloadRun {
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .unwrap_or_else(|error| panic!("{error}: {name} needs a GPU adapter"));
    let mut run = BandMenu::new(&shared, count);
    let mut warmup = plant::Warmup::default();
    for _ in 0..WARMUP {
        run.wait();
        let mark = warmup.start();
        run.frame();
        warmup.add(mark);
    }
    let mut tally = Tally::default();
    run.wait();
    let plant = warmup.plant(FRAMES);
    let span = CpuReading::start();
    for frame in 0..FRAMES {
        if frame > 0 {
            run.wait();
        }
        let before = Mark::start();
        run.frame();
        plant.frame();
        let after = Mark::end();
        plant.helper();
        tally.add(before, after, 1, 1);
    }
    run.wait();
    tally.span(span, CpuReading::end());
    plant.finish();
    assert!(
        !shared.is_lost(),
        "{name}: the device was lost: a hollow run"
    );
    tally.into_run(name.to_owned(), TOOL.is_advisory(name))
}

/// Run [`FX_BURST_64`]: [`WARMUP`] ticks, then [`FX_FRAMES`] measured
/// ticks, each started once the last has completed (that wait outside the
/// measured interval, as in [`run_one`]), with one more reading spanning
/// every measured tick and wait (F-192 Part C).
///
/// # Panics
///
/// Without a GPU adapter, when a tick does not complete in 10 s, or on a
/// lost device.
fn run_burst_tick(name: &str) -> WorkloadRun {
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .unwrap_or_else(|error| panic!("{error}: {name} needs a GPU adapter"));
    let mut run = BurstTick::new(&shared);
    let mut warmup = plant::Warmup::default();
    for _ in 0..WARMUP {
        run.wait();
        let mark = warmup.start();
        run.frame();
        warmup.add(mark);
    }
    let mut tally = Tally::default();
    run.wait();
    let plant = warmup.plant(FX_FRAMES);
    let span = CpuReading::start();
    for frame in 0..FX_FRAMES {
        if frame > 0 {
            run.wait();
        }
        let before = Mark::start();
        run.frame();
        plant.frame();
        let after = Mark::end();
        plant.helper();
        tally.add(before, after, 1, 1);
    }
    run.wait();
    tally.span(span, CpuReading::end());
    plant.finish();
    assert!(
        !shared.is_lost(),
        "{name}: the device was lost: a hollow run"
    );
    tally.into_run(name.to_owned(), TOOL.is_advisory(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_are_name_prefixes() {
        assert!(selects(&[], "render/rrect_tick"));
        let lines = ["render/lines".to_owned()];
        assert!(selects(&lines, "render/lines_tick") && !selects(&lines, "render/rrect_tick"));
        assert!(selects(&["host/".to_owned()], "host/idle_tick"));
    }

    /// Every workload, in report order: one line per workload, outside the test so a new
    /// workload adds a line here, not to the test body.
    const REPORT_ORDER: &[&str] = &[
        "host/idle_tick",
        "host/pointer_frame",
        "host/paced_idle",
        "host/paced_parked",
        "host/paced_frame",
        "host/paced_prewarmed",
        "host/pointer_frame_deferring",
        "host/paced_frame_deferring",
        "core/cell_store",
        "core/cell_store_equal",
        "core/rows_1k_none",
        "core/rows_1k_1pct",
        "core/rows_1k_all",
        "core/rows_4k_none",
        "core/rows_4k_1pct",
        "core/rows_4k_all",
        "core/layout_leaf_1k",
        "core/layout_resize_1k",
        "core/layout_resize_100k",
        "core/layout_boxed_1k",
        "core/layout_grid_auto_1k",
        "core/layout_text_1k",
        "core/layout_text_resize_1k",
        "core/layout_text_resize_seen_1k",
        "core/layout_text_resize_cut_1k",
        "core/layout_text_resize_cut_jump_1k",
        "core/layout_text_resize_bold_1k",
        "core/layout_text_decorated_1k",
        "core/layout_text_paint_1k",
        "core/layout_text_tofu_resize_1k",
        "core/layout_text_tofu_basic_resize_1k",
        "core/numeric_decorated_1k",
        "core/numeric_decorated_2x_1k",
        "core/icons_1k",
        "core/pointer_1k",
        "core/hit_100k",
        "core/hit_100k_append",
        "core/hit_10k_move",
        "core/focus_1k",
        "core/focus_tabs_1k",
        "core/focus_scopes_1k",
        "core/focus_scopes_1k_unmarked",
        "core/key_route",
        "core/key_route_typing",
        "core/key_route_both",
        "core/key_route_deadline",
        "core/key_route_unfocused",
        "core/key_route_unfocused_home",
        "core/key_route_unfocused_homes_4",
        "core/key_route_unfocused_stale_4",
        "core/reconcile_10k_equal",
        "core/reconcile_10k_one",
        "core/reconcile_10k_move",
        "core/reconcile_10k_move_down",
        "core/paint_tick",
        "core/paint_equal",
        "core/paint_full",
        "core/paint_tick_full",
        "core/paint_first_full",
        "core/paint_second_full",
        "core/paint_wake_frame",
        "core/paint_wake_128",
        "core/paint_wake_sparse",
        "core/paint_wake_scroll",
        "core/paint_wake_scroll_pending",
        "core/paint_scroll",
        "core/paint_wake_scroll_outside",
        "core/paint_wake_resize_pending",
        "core/paint_wake_move_all",
        "core/chain_tick_pct10",
        "core/chain_tick_pct100",
        "core/chain_tick_sub",
        "core/chain_tick_locale",
        "core/num_format",
        "core/palette_equal",
        "core/caret_stops",
        "core/oneshot_hidden_64",
        "core/loop_scroll_outside",
        "core/loop_move_outside",
        "core/loop_toggle",
        "core/loop_move_all",
        "widgets/feel_switch_1k",
        "widgets/feel_override_1k",
        "widgets/scheme_switch_1k",
        "widgets/reconcile_10k_equal",
        "widgets/release_ease_1k",
        "widgets/scheme_fade_start_1k",
        "widgets/scheme_fade_frame_1k",
        "widgets/feel_switch_parts",
        "widgets/feel_switch_generic",
        "widgets/declared_part_paint_1k",
        "widgets/declared_part_paint_1k_styled",
        "widgets/declared_part_paint_1k_lent",
        "widgets/room_paint_switch",
        "widgets/spinner_tick",
        "widgets/busy_bar_tick",
        "widgets/field_type_2k",
        "widgets/icon_paint_1k",
        "widgets/menu_hover_40",
        "widgets/menu_hover_256",
        "widgets/app_root_input",
        "widgets/scheme_switch_ext_1k",
        "widgets/palette_switch_1k",
        "widgets/palette_switch_ext_1k",
        "widgets/colour_paint_1k",
        "widgets/colour_base_paint_1k",
        "widgets/colour_token_paint_1k",
        "list/scroll_in_window_1k",
        "list/scroll_in_window_100k",
        "list/scroll_in_window_10m",
        "list/step_1k",
        "list/step_100k",
        "list/step_10m",
        "list/jump_1k",
        "list/jump_100k",
        "list/jump_10m",
        "list/fling_100k",
        "table/tick_256x50",
        "table/tick_256x50_actions",
        "table/tick_256x50_alerts",
        "table/arrow",
        "table/scroll_in_window_1k",
        "table/scroll_in_window_100k",
        "table/sorted_shift_1",
        "table/sorted_shift_1_anchored",
        "table/step_past_pool",
        "table/thumb_drag_100k_30x20",
        "table/thumb_drag_cold_100k",
        "table/thumb_drag_cold_1m",
        "table/thumb_drag_text_100k",
        "table/fling_100k_8col",
        "table/sorted_ticks_300",
        "table/sorted_ticks_300_cursor",
        "table/sorted_ticks_300_cursor_ticking",
        "table/resort_apply_100k",
        "table/scroll_in_window_1m",
        "table/arrow_fed_100k",
        "table/resize_drag_100k",
        "table/resize_drag_text_100k",
        "table/hscroll_pinned",
        "table/thumb_drag_100k_30x20_pinned",
        "table/pinned_crossing_pair",
        "table/totals_filter",
        "data/resort_100k",
        "data/merge_ticks_300_100k",
        "data/burst_3000_1m",
        "data/totals_only_1m",
        "chart/ticks_money_12",
        "chart/bars_96_data",
        "chart/bars_1000_data",
        "chart/resize_drag",
        "chart/scheme_switch",
        "chart/locale_switch",
        "chart/hover_bars",
        "chart/hover_days_365",
        "chart/hover_still",
        "chart/readout_hidden",
        "chart/idle",
        "render/rrect_tick",
        "render/lines_tick",
        "render/quads_145k_churn",
        "render/quads_145k_churn_held",
        "render/quads_145k_class_flip",
        "render/list_2k_scroll",
        "render/list_2k_resize",
        "render/list_2k_move",
        "render/list_2k_reshape",
        "render/list_flush_2k_resize",
        "render/rrect_damaged_tick",
        "render/lines_damaged_tick",
        "render/list_2k_damaged_row",
        "render/glyphs_tick",
        "render/glyphs_turned_tick",
        "render/mixed_quads_glyphs_tick",
        "render/glyphs_emoji_tick",
        "render/feel_switch_1k",
        "render/scroll_keys_100",
        "render/scroll_keys_1k",
        "render/key_hover_1k",
        "render/key_hover_10k",
        "render/key_press_1k",
        "render/key_press_10k",
        "render/key_hover_whole_after_rects_1k",
        "render/empty_full",
        "render/rows_1k_scroll_1",
        "render/rows_1k_scroll_subpx",
        "render/rows_1k_pan_pane",
        "render/rows_1k_whole",
        "render/rows_4k_scroll_1",
        "render/rows_4k_scroll_subpx",
        "render/rows_4k_pan_pane",
        "render/rows_4k_whole",
        "render/composite_only",
        "render/composite_dim",
        "render/band_tick",
        "render/band_tick_busy",
        "render/spinner_tick",
        "render/band_menu_40",
        "fx/burst_64",
    ];

    /// Each bar names a workload of the renderer's, once.
    #[test]
    fn every_ceiling_names_a_workload() {
        for (i, ceiling) in CEILINGS.iter().enumerate() {
            let workload = ceiling.workload;
            assert!(names().iter().any(|n| n == workload), "{workload}");
            assert!(
                ceiling.bar > 0.0 && !ceiling.source.is_empty(),
                "{workload}"
            );
            assert!(
                CEILINGS[..i].iter().all(|c| c.workload != workload),
                "{workload}"
            );
        }
        let band_menu = Ceiling {
            workload: "render/band_menu_40",
            bar: 200_000.0,
            source: "design 1.4 M2",
        };
        let hover_bars = Ceiling {
            workload: "chart/hover_bars",
            bar: 100_000.0,
            source: "charts design 1.14 §9.2",
        };
        assert_eq!(CEILINGS, &[band_menu, hover_bars]);
    }

    /// Every workload, in report order.
    #[test]
    fn the_workloads_are_named_in_report_order() {
        assert_eq!(names(), REPORT_ORDER);
    }

    /// The shaping resizes, the busy band tick (F-867), the table's text
    /// drags, the cursor's cell ticks and the pinned table's crossing alone
    /// are advisory, and they are workloads.
    #[test]
    fn the_shaping_resizes_and_the_busy_band_tick_alone_are_advisory() {
        let advisory = [
            "core/layout_text_resize_1k",
            "core/layout_text_resize_cut_1k",
            "core/layout_text_resize_cut_jump_1k",
            "core/layout_text_resize_bold_1k",
            "core/layout_text_tofu_resize_1k",
            "core/layout_text_tofu_basic_resize_1k",
            "render/band_tick_busy",
            "table/thumb_drag_text_100k",
            "table/resize_drag_text_100k",
            "table/sorted_ticks_300_cursor",
            "table/sorted_ticks_300_cursor_ticking",
            "table/pinned_crossing_pair",
        ];
        assert_eq!(
            TOOL.advisory
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>(),
            advisory
        );
        for name in advisory {
            assert!(TOOL.is_advisory(name));
            assert!((TOOL.names)().iter().any(|listed| listed == name));
        }
    }
}
