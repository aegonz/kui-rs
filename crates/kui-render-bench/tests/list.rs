//! The list scene's acceptance checks: its draws do not grow with
//! its rows, the order ring takes 4 bytes per ordered instance, wgpu
//! allocates the same at 200 and 2,000 rows, a scroll or a theme computes
//! no footprint, layer or list, a crosshair move or a row reshape walks
//! as few layering entries at 20,000 rows as at 200, flush rows draw as
//! many draws as spaced ones (F-143), and the layered encode draws the
//! per-run reference's picture. Needs the Metal adapter; never skipped.

use kui_render::{DeviceOptions, DeviceShared};
use kui_render_bench::acceptance::{CROSSHAIR, Pacing, PhaseReport, SceneRun};
use kui_render_bench::counters::{self, Counting};
use kui_render_bench::scenes::SceneGrid;
use kui_render_bench::scenes::list::{ListRows, ListScale, ListScene, ListSize, ListStyle};
use kui_render_bench::scenes::quads::Phase;

#[global_allocator]
static ALLOC: Counting = counters::counting();

/// Each phase's fenced frames at `size`, on `shared`.
fn reports(shared: &std::sync::Arc<DeviceShared>, size: ListSize) -> Vec<PhaseReport> {
    reports_of(shared, size, ListScene::new(size).phases())
}

/// The fenced frames of `phases`, in order, on a new list of `size`.
fn reports_of(
    shared: &std::sync::Arc<DeviceShared>,
    size: ListSize,
    phases: &[Phase],
) -> Vec<PhaseReport> {
    styled_reports(shared, ListScene::new(size), phases)
}

/// The fenced frames of `phases`, in order, on `scene`.
fn styled_reports(
    shared: &std::sync::Arc<DeviceShared>,
    scene: ListScene,
    phases: &[Phase],
) -> Vec<PhaseReport> {
    let mut run = SceneRun::with_grid(shared, Box::new(scene), 0);
    phases
        .iter()
        .map(|&phase| {
            let report = run.phase(phase, Pacing::Fenced, 120);
            eprintln!("{}", report.line());
            report
        })
        .collect()
}

#[test]
fn list_draws_and_allocations_do_not_grow_with_rows() {
    // A device of its own: wgpu sizes its pooled usage trackers to the
    // device's resource count, so another test's resources on a shared
    // device could add a reallocation to a measured frame.
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let (large, small) = (
        reports(&shared, ListSize::Rows2k),
        reports(&shared, ListSize::Rows200),
    );
    for (large, small) in large.iter().zip(&small) {
        let lines = format!("\n{}\n{}", large.line(), small.line());
        assert_eq!(large.phase, small.phase);
        assert!(
            large.draws <= 24 && small.draws <= 24 && large.draws.abs_diff(small.draws) <= 2,
            "draws grow with rows:{lines}"
        );
        // The crosshair's two hairs, once a move phase added them.
        let crosshair = matches!(large.phase, Phase::Move | Phase::MoveFlat | Phase::Reshape);
        let hairs = 2 * u32::from(crosshair);
        assert_eq!(
            (large.instances, small.instances),
            (12_120 + hairs, 1_320 + hairs),
            "{lines}"
        );
        // The crosshair runs where the scroll left each list: a hair that
        // crosses a panel's edge there changes its layer and rebuilds the
        // lists, which the other list may not do. New lists compare it
        // (`a_move_or_a_reshape_walks_no_more_of_a_longer_list`).
        if !crosshair {
            assert_eq!(
                large.wgpu_allocs_per_frame(),
                small.wgpu_allocs_per_frame(),
                "wgpu allocations per frame depend on the rows:{lines}"
            );
        }
        assert!(
            small.wgpu_allocs > 0,
            "the region guard counts wgpu's allocations"
        );
        for report in [large, small] {
            assert_eq!(report.own_allocs, 0, "{}", report.line());
            assert_eq!(report.order_mismatches, 0, "{}", report.line());
            // Every instance draws through the order ring: no run of the
            // scene is a direct unit.
            assert_eq!(
                report.ordered_instances,
                report.instances,
                "{}",
                report.line()
            );
            match report.phase {
                // Structural: every frame builds its lists, 4 bytes per
                // ordered instance.
                Phase::First => assert_eq!(
                    (report.lists_built, report.order_bytes),
                    (120, 120 * 4 * u64::from(report.instances)),
                    "{}",
                    report.line()
                ),
                // Every footprint again: the positive control for the
                // scroll's and the theme's none.
                Phase::Resize => assert!(
                    report.footprint_writes >= 120 * 3 * u64::from(report.instances / 6),
                    "{}",
                    report.line()
                ),
                Phase::FullScroll | Phase::FullTheme => assert_eq!(
                    (
                        report.footprint_writes,
                        report.layer_writes,
                        report.lists_built
                    ),
                    (0, 0, 0),
                    "{}",
                    report.line()
                ),
                _ => {}
            }
        }
    }
}

/// Flush rows (F-143): at scale 2 and at scale 1, every phase of the
/// 2,000-row flush list draws at most 24 draws, within 2 of its reference
/// (the same rows 2 pt apart, borders snapped), with the same instances.
/// The positive control: `ui/list`'s spaced rows at scale 1, whose
/// unsnapped borders keep the padded test, chain their layers, two a row.
#[test]
fn flush_rows_draw_as_many_as_spaced_ones() {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let phases = ListScene::new(ListSize::Rows2k).phases();
    for pair in ListStyle::FLUSH.chunks(2) {
        let [flush, spaced] = [pair[0], pair[1]].map(|style| {
            styled_reports(
                &shared,
                ListScene::with_style(ListSize::Rows2k, style),
                phases,
            )
        });
        for (flush, spaced) in flush.iter().zip(&spaced) {
            let lines = format!("\n{}\n{}", flush.line(), spaced.line());
            assert_eq!(flush.phase, spaced.phase);
            assert!(
                flush.draws <= 24 && spaced.draws <= 24 && flush.draws.abs_diff(spaced.draws) <= 2,
                "flush rows draw more:{lines}"
            );
            assert_eq!(flush.instances, spaced.instances, "{lines}");
            assert_eq!(
                (flush.own_allocs, flush.order_mismatches),
                (0, 0),
                "{lines}"
            );
        }
    }
    let chained = ListScene::with_style(
        ListSize::Rows200,
        ListStyle {
            rows: ListRows::Spaced,
            scale: ListScale::X1,
        },
    );
    let first = styled_reports(&shared, chained, &[Phase::First]);
    assert!(
        first[0].draws >= 2 * ListSize::Rows200.rows(),
        "touching padded rows chain: {}",
        first[0].line()
    );
}

/// The layering work of a phase's frames: footprints, offsets and
/// entries walked.
fn work(report: &PhaseReport) -> [u64; 3] {
    [
        report.footprint_writes,
        report.layer_writes,
        report.entries_walked,
    ]
}

/// A crosshair move (its rows under the root, or inside the list's
/// content) and a reshape of a row on screen, each run on a new list, do
/// the same layering work, draws and wgpu allocations at 200 rows and at
/// 20,000, with none of their own, and walk at most 16 entries a frame:
/// what they cost follows what changed, not the list. The reshape computes
/// its row's three footprints and the move its two hairs' (the positive
/// control that each phase layers).
///
/// Over these frames (the 60 warm-up and 120 measured of each phase) the
/// hairs, once over the first band's panels in the warm-up, stay over
/// one, so no measured frame changes a hair's layer. A frame that does
/// rebuilds the draw lists, and walks the hair's group's profile whole
/// when the hair was its kind's only top (the acceptance run's longer
/// phases show it): more frames here could pass the 16-entry bound by
/// design, not by a fault.
#[test]
fn a_move_or_a_reshape_walks_no_more_of_a_longer_list() {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let (large, small) = (
        reports_of(&shared, ListSize::Rows20k, &CROSSHAIR),
        reports_of(&shared, ListSize::Rows200, &CROSSHAIR),
    );
    for (large, small) in large.iter().zip(&small) {
        let lines = format!("\n{}\n{}", large.line(), small.line());
        assert_eq!(large.phase, small.phase);
        assert_eq!(work(large), work(small), "{lines}");
        assert_eq!(
            (large.draws, large.wgpu_allocs_per_frame()),
            (small.draws, small.wgpu_allocs_per_frame()),
            "{lines}"
        );
        for report in [large, small] {
            assert_eq!(
                (report.own_allocs, report.order_mismatches),
                (0, 0),
                "{}",
                report.line()
            );
        }
        let [footprints, layers, walked] = work(large).map(|n| n / u64::from(large.frames));
        let least = if large.phase == Phase::Reshape { 3 } else { 2 };
        assert!(
            footprints >= least && layers >= least && walked <= 16,
            "{lines}"
        );
    }
}

/// The list drawn with layered order lists equals the per-run reference
/// (one draw per run), pixel for pixel, after each phase, at 200 and 2,000
/// rows, and after the crosshair phases at 20,000; so do the flush rows and
/// their reference at both scales, at 200 rows; the theme, the scroll, the
/// resize, the moves and the reshape each change the picture (the
/// comparison sees a change).
#[cfg(feature = "metrics")]
#[test]
fn list_layered_equals_per_run() {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let scenes = [ListSize::Rows200, ListSize::Rows2k, ListSize::Rows20k]
        .map(ListScene::new)
        .into_iter()
        .chain(ListStyle::FLUSH.map(|style| ListScene::with_style(ListSize::Rows200, style)));
    for scene in scenes {
        let size = scene.size();
        // 60,000 per-run draws a frame at 20,000 rows: only the phases
        // whose layering is new there.
        let phases: &[Phase] = if size == ListSize::Rows20k {
            &CROSSHAIR
        } else {
            scene.phases()
        };
        let (runs, style) = (3 * scene.segments(), scene.style());
        // The crosshair's two hairs, each one run, once a move phase added
        // them.
        let mut hairs = 0;
        let mut layered = SceneRun::with_grid(&shared, Box::new(scene.clone()), 0);
        let mut reference = SceneRun::with_grid(&shared, Box::new(scene), 0);
        reference.set_reference(true);
        let mut last = layered.pixels(&shared);
        for &phase in phases {
            if matches!(phase, Phase::Move | Phase::MoveFlat) {
                hairs = 2;
            }
            for _ in 0..3 {
                let (a, b) = (layered.frame(phase), reference.frame(phase));
                assert!(
                    a.draws <= 24 && b.draws == runs + hairs,
                    "{} {}",
                    a.draws,
                    b.draws
                );
            }
            let (a, b) = (layered.pixels(&shared), reference.pixels(&shared));
            let differing =
                |p: &[u8], q: &[u8]| p.chunks(4).zip(q.chunks(4)).filter(|(x, y)| x != y).count();
            assert_eq!(
                differing(&a, &b),
                0,
                "{} rows, {:?}, phase {}",
                size.rows(),
                style,
                phase.name()
            );
            if !matches!(phase, Phase::First | Phase::Tick) {
                assert!(
                    differing(&a, &last) > 0,
                    "{} rows, {:?}, phase {} changed nothing",
                    size.rows(),
                    style,
                    phase.name()
                );
            }
            last = a;
        }
    }
}
