//! The timing-check workloads (`kui-render-bench ab`): the renderer's on
//! this machine's GPU, in process and through the binary the gate script
//! runs (never skipped: the gate needs the adapter), and the host's window
//! loop on the stub core and the theme's and builder's frames, through the
//! binary.

use std::process::Command;
use std::sync::Mutex;

use kui_render_bench::ab::compare::WorkloadRun;
use kui_render_bench::ab::{self, render};
use kui_render_bench::counters::{self, Counting};

#[global_allocator]
static ALLOCATOR: Counting = counters::counting();

/// The tests share the GPU.
static GPU: Mutex<()> = Mutex::new(());

fn check(runs: &[WorkloadRun], names: &[&str]) {
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(measured, names);
    for run in runs {
        // `fx/burst_64` measures 60 emitter ticks; every other render row 240.
        let frames = if run.workload.starts_with("fx/") {
            60
        } else {
            240
        };
        assert_eq!((run.frames, run.published), (frames, frames), "{run:?}");
        // The busy band tick alone reports without gating (F-867).
        assert_eq!(
            run.advisory,
            run.workload == "render/band_tick_busy",
            "{run:?}"
        );
        // wgpu allocates on every frame that submits (38 times today): a count
        // of zero would mean the process counter is not counting. Sub-pixel
        // scroll workloads stay on the same whole device pixel and return
        // `IdenticalComposite` without submitting, so they allocate nothing.
        assert!(run.thread_instructions > 0, "{run:?}");
        if run.workload.ends_with("_scroll_subpx") {
            assert_eq!((run.allocs, run.alloc_bytes), (0, 0), "{run:?}");
        } else {
            assert!(run.allocs > 0, "{run:?}");
        }
        // F-192 Part C: a render run carries its span, which holds every
        // measured frame (and the waits between them) on the frame thread,
        // and the process's other threads besides (the host and core runs,
        // which carry none, are checked in their own tests).
        assert!(
            run.workload.starts_with("render/") || run.workload.starts_with("fx/"),
            "{run:?}"
        );
        assert!(
            run.span_thread_instructions >= run.thread_instructions
                && run.span_process_instructions >= run.span_thread_instructions,
            "{run:?}"
        );
    }
}

/// Every render row once, in this process. The two 10,000-key boards
/// (F-580) are most of its time: each builds its board and draws 300
/// frames of a 10,000-key window at the test profile's opt-level, about
/// 30 to 45 s of the run (13.5 s before them), and the floor runs it twice.
#[test]
fn a_render_run_reports_what_the_names_list() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let runs = ab::measure_workloads(&render::TOOL, &["render/".to_owned()]).unwrap();
    check(
        &runs,
        &[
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
        ],
    );
    // An open menu's hover step in the band (design 1.4 §10, M2's
    // renderer half) costs at most 200,000 frame-thread instructions a
    // frame in release, the window's own step included: 166,222 there
    // (2026-12-16), 16.9 % under. The timing check holds that bar (its
    // ceiling rule, `render::CEILINGS`), in the release build it measures.
    // This test is a smoke check in the profile it is built in, each with
    // its own bar: the floor's bench profile (thin LTO, 16 codegen units)
    // counts about 170,570, held under 240,000; the dev profile (opt-level
    // 1, debug assertions) 494,504 to 506,540 over three runs, and with
    // every feature on (`--all-features`, as clippy and the floor build
    // it) 500,733 to 510,502, held under 600,000 (2026-12-16).
    let menu = runs
        .iter()
        .find(|run| run.workload == "render/band_menu_40")
        .unwrap();
    let per_frame = menu.thread_instructions / menu.frames.max(1);
    let bar = if cfg!(debug_assertions) {
        600_000
    } else {
        240_000
    };
    assert!(
        per_frame <= bar,
        "render/band_menu_40: {per_frame} frame-thread instructions a frame, over this \
         profile's smoke bar of {bar}. The real bar is the timing check's ceiling \
         (render::CEILINGS, 200,000 in release). If the release count is still under it, \
         raise this smoke bar. If it is past it, cut the cost this change adds, or raise \
         CEILINGS in the same PR (in a PR of its own when a toolchain, wgpu or macOS update \
         moved it), with a `ceiling-change:` line and the release reading; that PR's check \
         fails, and it merges only by hand, with the owner's yes (the A/B check notes, \
         \"Crossing a ceiling\")"
    );
}

/// The overlay band's emitter row (R4-4ab M9): 64 live emitters, 60
/// measured ticks, each a submitted composite (wgpu allocates there), with
/// its span read like every render row's.
#[test]
fn an_fx_run_reports_what_the_names_list() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let runs = ab::measure_workloads(&render::TOOL, &["fx/".to_owned()]).unwrap();
    check(&runs, &["fx/burst_64"]);
}

const EXPECTED_AB_LIST: &str = "\
host/idle_tick\nhost/pointer_frame\nhost/paced_idle\nhost/paced_parked\n\
host/paced_frame\nhost/paced_prewarmed\nhost/pointer_frame_deferring\n\
host/paced_frame_deferring\n\
core/cell_store\ncore/cell_store_equal\n\
core/rows_1k_none\ncore/rows_1k_1pct\ncore/rows_1k_all\ncore/rows_4k_none\n\
core/rows_4k_1pct\ncore/rows_4k_all\n\
core/layout_leaf_1k\ncore/layout_resize_1k\ncore/layout_resize_100k\ncore/layout_boxed_1k\ncore/layout_grid_auto_1k\n\
core/layout_text_1k\n\
core/layout_text_resize_1k (advisory: its ten shapes a frame are about 90 % of it, and \
allocate; core/layout_text_resize_seen_1k gates kui-core's share)\n\
core/layout_text_resize_seen_1k\n\
core/layout_text_resize_cut_1k (advisory: its ellipsis cuts are most of it, and \
allocate; perfcheck holds its allocations)\n\
core/layout_text_resize_cut_jump_1k (advisory: its ten ellipsis cuts a frame are most of \
it, and allocate; perfcheck holds its allocations)\n\
core/layout_text_resize_bold_1k (advisory: its ten shapes a frame are most of it, and \
allocate; perfcheck holds its allocations)\n\
core/layout_text_decorated_1k\n\
core/layout_text_paint_1k\n\
core/layout_text_tofu_resize_1k (advisory: its ten shapes a frame walk the host's \
fallback faces, which differ by machine; perfcheck holds its allocations)\n\
core/layout_text_tofu_basic_resize_1k (advisory: its ten shapes a frame walk the host's \
fallback faces, which differ by machine; perfcheck holds its allocations)\n\
core/numeric_decorated_1k\ncore/numeric_decorated_2x_1k\n\
core/icons_1k\ncore/pointer_1k\ncore/hit_100k\ncore/hit_100k_append\ncore/hit_10k_move\n\
core/focus_1k\ncore/focus_tabs_1k\ncore/focus_scopes_1k\n\
core/focus_scopes_1k_unmarked\ncore/key_route\n\
core/key_route_typing\ncore/key_route_both\ncore/key_route_deadline\n\
core/key_route_unfocused\ncore/key_route_unfocused_home\n\
core/key_route_unfocused_homes_4\ncore/key_route_unfocused_stale_4\n\
core/reconcile_10k_equal\ncore/reconcile_10k_one\ncore/reconcile_10k_move\n\
core/reconcile_10k_move_down\n\
core/paint_tick\ncore/paint_equal\ncore/paint_full\n\
core/paint_tick_full\ncore/paint_first_full\ncore/paint_second_full\n\
core/paint_wake_frame\ncore/paint_wake_128\ncore/paint_wake_sparse\n\
core/paint_wake_scroll\ncore/paint_wake_scroll_pending\ncore/paint_scroll\n\
core/paint_wake_scroll_outside\n\
core/paint_wake_resize_pending\ncore/paint_wake_move_all\n\
core/chain_tick_pct10\ncore/chain_tick_pct100\ncore/chain_tick_sub\n\
core/chain_tick_locale\n\
core/num_format\ncore/palette_equal\ncore/caret_stops\ncore/oneshot_hidden_64\n\
core/loop_scroll_outside\ncore/loop_move_outside\ncore/loop_toggle\n\
core/loop_move_all\n\
widgets/feel_switch_1k\nwidgets/feel_override_1k\nwidgets/scheme_switch_1k\n\
widgets/reconcile_10k_equal\nwidgets/release_ease_1k\n\
widgets/scheme_fade_start_1k\nwidgets/scheme_fade_frame_1k\n\
widgets/feel_switch_parts\nwidgets/feel_switch_generic\n\
widgets/declared_part_paint_1k\nwidgets/declared_part_paint_1k_styled\n\
widgets/declared_part_paint_1k_lent\nwidgets/room_paint_switch\n\
widgets/spinner_tick\nwidgets/busy_bar_tick\n\
widgets/field_type_2k\n\
widgets/icon_paint_1k\n\
widgets/menu_hover_40\nwidgets/menu_hover_256\n\
widgets/app_root_input\n\
widgets/scheme_switch_ext_1k\nwidgets/palette_switch_1k\nwidgets/palette_switch_ext_1k\n\
widgets/colour_paint_1k\nwidgets/colour_base_paint_1k\nwidgets/colour_token_paint_1k\n\
list/scroll_in_window_1k\nlist/scroll_in_window_100k\nlist/scroll_in_window_10m\n\
list/step_1k\nlist/step_100k\nlist/step_10m\n\
list/jump_1k\nlist/jump_100k\nlist/jump_10m\nlist/fling_100k\n\
table/tick_256x50\ntable/tick_256x50_actions\ntable/tick_256x50_alerts\ntable/arrow\n\
table/scroll_in_window_1k\ntable/scroll_in_window_100k\ntable/sorted_shift_1\n\
table/sorted_shift_1_anchored\ntable/step_past_pool\n\
table/thumb_drag_100k_30x20\ntable/thumb_drag_cold_100k\ntable/thumb_drag_cold_1m\n\
table/thumb_drag_text_100k (advisory: its text columns shape names never shown on most \
frames, which allocates until kui-text's shape cache follows (design 1.5 §10); \
table/thumb_drag_100k_30x20 gates the table's share)\n\
table/fling_100k_8col\ntable/sorted_ticks_300\n\
table/sorted_ticks_300_cursor (advisory: table/sorted_ticks_300 on a source that keeps \
the cursor's row in a cell of its own; the difference between the two is that cell's \
standing cost, while no drained row is the cursor's)\n\
table/sorted_ticks_300_cursor_ticking (advisory: table/sorted_ticks_300_cursor with the \
cursor on a ticking row, whose slot changes and whose row is copied into its cell every \
frame)\ntable/resort_apply_100k\n\
table/scroll_in_window_1m\ntable/arrow_fed_100k\ntable/resize_drag_100k\n\
table/resize_drag_text_100k (advisory: each frame cuts the names in view at a width \
never seen and shapes each cut, which allocates (a name that fits keeps its shape); \
table/resize_drag_100k gates the table's share)\n\
table/hscroll_pinned\ntable/thumb_drag_100k_30x20_pinned\ntable/pinned_crossing_pair \
(advisory: priced, not gated: each step rebuilds the table twice, mounting and unmounting \
the panes' nodes; table/hscroll_pinned and table/thumb_drag_100k_30x20_pinned gate the \
split table's frames)\ntable/totals_filter\n\
data/resort_100k\ndata/merge_ticks_300_100k\ndata/burst_3000_1m\ndata/totals_only_1m\n\
chart/ticks_money_12\nchart/bars_96_data\nchart/bars_1000_data\nchart/resize_drag\n\
chart/scheme_switch\nchart/locale_switch\nchart/hover_bars\nchart/hover_days_365\n\
chart/hover_still\nchart/readout_hidden\nchart/idle\n\
render/rrect_tick\nrender/lines_tick\nrender/quads_145k_churn\n\
render/quads_145k_churn_held\nrender/quads_145k_class_flip\nrender/list_2k_scroll\n\
render/list_2k_resize\nrender/list_2k_move\nrender/list_2k_reshape\n\
render/list_flush_2k_resize\nrender/rrect_damaged_tick\nrender/lines_damaged_tick\n\
render/list_2k_damaged_row\nrender/glyphs_tick\nrender/glyphs_turned_tick\n\
render/mixed_quads_glyphs_tick\nrender/glyphs_emoji_tick\nrender/feel_switch_1k\n\
render/scroll_keys_100\nrender/scroll_keys_1k\n\
render/key_hover_1k\nrender/key_hover_10k\nrender/key_press_1k\n\
render/key_press_10k\n\
render/key_hover_whole_after_rects_1k\n\
render/empty_full\n\
render/rows_1k_scroll_1\nrender/rows_1k_scroll_subpx\nrender/rows_1k_pan_pane\n\
render/rows_1k_whole\nrender/rows_4k_scroll_1\nrender/rows_4k_scroll_subpx\n\
render/rows_4k_pan_pane\nrender/rows_4k_whole\nrender/composite_only\n\
render/composite_dim\n\
render/band_tick\n\
render/band_tick_busy (advisory: back to back, its staging ring waits on the GPU and \
its polls, staged writes and submits do the work of whichever earlier submissions \
completed (F-867); render/band_tick gates the in-place route of the same scene)\n\
render/spinner_tick\n\
render/band_menu_40\n\
fx/burst_64\n";

#[test]
fn the_binary_lists_and_measures_the_render_workloads() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let list = Command::new(exe).args(["ab", "list"]).output().unwrap();
    assert!(list.status.success(), "{list:?}");
    assert_eq!(String::from_utf8_lossy(&list.stdout), EXPECTED_AB_LIST);
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = Command::new(exe)
        .args(["ab", "run", "--workload", "render/lines_tick"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    check(&runs, &["render/lines_tick"]);
    // A selector that matches nothing is refused, not an empty pass.
    let none = Command::new(exe)
        .args(["ab", "run", "--workload", "grid/"])
        .output()
        .unwrap();
    assert_eq!(none.status.code(), Some(2), "{none:?}");
}

/// The hit-test workloads and the focus one, measured through the binary
/// as the gate does: warm, a pointer move's dispatch, frame and re-test
/// allocate nothing, and so do a tape's mount and the index's extension, a
/// move, and a click's or a Tab's focus move, and a key press with or with
/// no focus. The test profile keeps debug checks, so each no-focus row's
/// frame checks its route here.
#[test]
fn the_hit_workloads_allocate_nothing_once_warm() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let output = Command::new(exe)
        .args([
            "ab",
            "run",
            "--workload",
            "core/pointer_1k",
            "--workload",
            "core/hit_",
            "--workload",
            "core/focus_",
            "--workload",
            "core/key_route",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(
        measured,
        [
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
            "core/key_route_unfocused_stale_4"
        ]
    );
    for run in &runs {
        let frames = if run.workload == "core/hit_100k_append" {
            240
        } else {
            2_400
        };
        assert_eq!((run.frames, run.published), (frames, frames), "{run:?}");
        assert!(!run.advisory && run.thread_instructions > 0, "{run:?}");
        assert_eq!((run.allocs, run.alloc_bytes), (0, 0), "{run:?}");
        // Only a render run reads a span (F-192 Part C).
        assert_eq!(
            (run.span_process_instructions, run.span_thread_instructions),
            (0, 0),
            "{run:?}"
        );
    }
}

/// The formatter's, the equal palette write's, the caret stops' and the
/// numeric table's workloads, measured through the binary as the gate does:
/// every frame measured, none allocating once warm.
#[test]
fn the_formatter_palette_caret_chain_and_anim_workloads_allocate_nothing_once_warm() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let output = Command::new(exe)
        .args([
            "ab",
            "run",
            "--workload",
            "core/chain_tick_",
            "--workload",
            "core/num_format",
            "--workload",
            "core/palette_equal",
            "--workload",
            "core/caret_stops",
            "--workload",
            "core/oneshot_hidden_64",
            "--workload",
            "core/loop_",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(
        measured,
        [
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
            "core/loop_move_all"
        ]
    );
    for run in &runs {
        assert_eq!((run.frames, run.published), (2_400, 2_400), "{run:?}");
        assert!(!run.advisory && run.thread_instructions > 0, "{run:?}");
        assert_eq!((run.allocs, run.alloc_bytes), (0, 0), "{run:?}");
    }
}

/// The table's ticks (plain, row actions on, alerts on), its arrow, its
/// scrolls inside the window and its shift, measured through the binary as
/// the gate does: warm, 256 applies and a frame that repaints the 50 shown
/// slots, a selection move and a frame that repaints the selection node, a
/// point of scroll that writes the port's and the bar's rows, or a shifting
/// publication that repaints at most 2 slots, allocate nothing; so do the
/// fed table's drags, fling, ticks (the cursor's cell's two, advisory),
/// re-sort, scroll, arrow and resize drag, but for the text drag and the
/// resize over names, whose shapes allocate (advisory; the resize over names
/// is 60 frames). So do a pinned table's sideways wheel, thumb drag and
/// crossing pair (advisory: priced, not gated), and a totals row's filter.
/// Each frame asserts its own visits and segments, so a run that completes
/// did each frame's work.
#[test]
fn the_table_workload_allocates_nothing_once_warm() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let output = Command::new(exe)
        .args(["ab", "run", "--workload", "table/"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(
        measured,
        [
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
            "table/totals_filter"
        ]
    );
    for run in &runs {
        // The drag in over names shapes every frame, to the least: 60
        // frames after 4.
        let fresh = run.workload == "table/resize_drag_text_100k";
        let frames = if fresh { 60 } else { 2_400 };
        assert_eq!((run.frames, run.published), (frames, frames), "{run:?}");
        assert!(run.thread_instructions > 0, "{run:?}");
        let text = run.workload == "table/thumb_drag_text_100k" || fresh;
        let cell = run.workload.starts_with("table/sorted_ticks_300_cursor");
        let crossing = run.workload == "table/pinned_crossing_pair";
        assert_eq!(run.advisory, text || cell || crossing, "{run:?}");
        if !text {
            assert_eq!((run.allocs, run.alloc_bytes), (0, 0), "{run:?}");
        }
        // Only a render run reads a span.
        assert_eq!(
            (run.span_process_instructions, run.span_thread_instructions),
            (0, 0),
            "{run:?}"
        );
    }
}

/// The data worker's workloads, measured through the binary as the gate
/// does: warm, a re-sort, a merge of ticks, a burst and totals-only ticks,
/// each with the order's rebuild and a box's fill, allocate nothing, and
/// every measured frame publishes.
#[test]
fn the_data_workloads_allocate_nothing_once_warm() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let output = Command::new(exe)
        .args(["ab", "run", "--workload", "data/"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(
        measured,
        [
            "data/resort_100k",
            "data/merge_ticks_300_100k",
            "data/burst_3000_1m",
            "data/totals_only_1m"
        ]
    );
    for run in &runs {
        assert!(run.frames > 0 && run.published == run.frames, "{run:?}");
        assert!(!run.advisory && run.thread_instructions > 0, "{run:?}");
        assert_eq!((run.allocs, run.alloc_bytes), (0, 0), "{run:?}");
        assert_eq!(
            (run.span_process_instructions, run.span_thread_instructions),
            (0, 0),
            "{run:?}"
        );
    }
}

/// The theme's and the builder's workloads, measured through the binary as
/// the gate does: warm, a feel or scheme switch and its frame, and the
/// builder's re-run over 10,000 equal leaves, allocate nothing. Each frame
/// asserts its own visits, so a run that completes did each frame's work.
/// A declared part's paint, styled through its catalog's look or lent its
/// fallback's row, costs at most 1.00 % more frame-thread instructions
/// than the kernel key's in the same run (in the test's build profile;
/// the gate's release rows bound the arms again).
#[test]
fn the_widgets_workloads_allocate_nothing_once_warm() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let output = Command::new(exe)
        .args(["ab", "run", "--workload", "widgets/"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(
        measured,
        [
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
        ]
    );
    for run in &runs {
        assert_eq!((run.frames, run.published), (2_400, 2_400), "{run:?}");
        assert!(!run.advisory && run.thread_instructions > 0, "{run:?}");
        assert_eq!((run.allocs, run.alloc_bytes), (0, 0), "{run:?}");
        // Only a render run reads a span.
        assert_eq!(
            (run.span_process_instructions, run.span_thread_instructions),
            (0, 0),
            "{run:?}"
        );
    }
    // Equal frame counts (above), so the totals compare as per-frame costs.
    let instructions = |name: &str| {
        runs.iter()
            .find(|run| run.workload == name)
            .map(|run| run.thread_instructions)
            .unwrap()
    };
    let key = instructions("widgets/declared_part_paint_1k");
    for arm in [
        "widgets/declared_part_paint_1k_styled",
        "widgets/declared_part_paint_1k_lent",
    ] {
        let cost = instructions(arm);
        assert!(
            cost * 100 <= key * 101,
            "{arm}: {cost} frame-thread instructions, more than 1.00 % over KEY's {key}"
        );
    }
    // A menu's hover step (design 1.4 §10, M2) costs at most 10,000
    // frame-thread instructions, in this build profile too: about 7,400
    // here and 4,900 in release at 40 and at 256 rows (2026-12-15).
    for menu in ["widgets/menu_hover_40", "widgets/menu_hover_256"] {
        let per_frame = instructions(menu) / 2_400;
        assert!(
            per_frame <= 10_000,
            "{menu}: {per_frame} frame-thread instructions a frame, over the bar of 10,000"
        );
    }
    // An app window's input, one a frame, its tooltip host's cold side
    // included (design 1.4 §7, E5), costs at most 15,000 frame-thread
    // instructions a frame, in this build profile too: about 10,960 here,
    // with every feature too, and 7,190 in release (2026-12-16).
    let per_frame = instructions("widgets/app_root_input") / 2_400;
    assert!(
        per_frame <= 15_000,
        "widgets/app_root_input: {per_frame} frame-thread instructions a frame, over the bar of \
         15,000"
    );
}

/// The host's workloads, measured as the gate measures them (a child of the
/// binary, its process-wide allocations counted by `kui-counters`):
/// warm, an idle tick and a pointer frame allocate nothing, paced or not;
/// every pointer move is one frame and an idle tick is none.
#[test]
fn the_host_workloads_allocate_nothing_once_warm() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let output = Command::new(exe)
        .args(["ab", "run", "--workload", "host/"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(
        measured,
        [
            "host/idle_tick",
            "host/pointer_frame",
            "host/paced_idle",
            "host/paced_parked",
            "host/paced_frame",
            "host/paced_prewarmed",
            "host/pointer_frame_deferring",
            "host/paced_frame_deferring"
        ]
    );
    for run in &runs {
        let frames = run.frames;
        assert_eq!(frames, 2_400, "{run:?}");
        let published = if matches!(
            run.workload.as_str(),
            "host/idle_tick" | "host/paced_idle" | "host/paced_parked"
        ) {
            0
        } else {
            frames
        };
        assert_eq!(run.published, published, "{run:?}");
        assert!(!run.advisory && run.thread_instructions > 0, "{run:?}");
        assert_eq!((run.allocs, run.alloc_bytes), (0, 0), "{run:?}");
        // Only a render run reads a span (F-192 Part C).
        assert_eq!(
            (run.span_process_instructions, run.span_thread_instructions),
            (0, 0),
            "{run:?}"
        );
        // Instructions per frame, for the record (no bar yet).
        eprintln!(
            "{}: {} frame-thread instructions per frame",
            run.workload,
            run.thread_instructions / frames
        );
    }
}
