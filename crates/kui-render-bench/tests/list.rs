//! The list scene's acceptance checks: its draws do not grow with
//! its rows, the order ring takes 4 bytes per ordered instance, wgpu
//! allocates the same at 200 and 2,000 rows, a scroll or a theme computes
//! no footprint, layer or list, and the layered encode draws the per-run
//! reference's picture. Needs the Metal adapter; never skipped.

use kui_render::{DeviceOptions, DeviceShared};
use kui_render_bench::acceptance::{Pacing, PhaseReport, SceneRun};
use kui_render_bench::counters::{self, Counting};
use kui_render_bench::scenes::SceneGrid;
use kui_render_bench::scenes::list::{ListScene, ListSize};
use kui_render_bench::scenes::quads::Phase;

#[global_allocator]
static ALLOC: Counting = counters::counting();

/// Each phase's fenced frames at `size`, on `shared`.
fn reports(shared: &std::sync::Arc<DeviceShared>, size: ListSize) -> Vec<PhaseReport> {
    let scene = ListScene::new(size);
    let phases = scene.phases();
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
        assert_eq!(
            (large.instances, small.instances),
            (12_120, 1_320),
            "{lines}"
        );
        assert_eq!(
            large.wgpu_allocs_per_frame(),
            small.wgpu_allocs_per_frame(),
            "wgpu allocations per frame depend on the rows:{lines}"
        );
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

/// The list drawn with layered order lists equals the per-run reference
/// (one draw per run), pixel for pixel, after each phase; the theme, the
/// scroll and the resize each change the picture (the comparison sees a
/// change).
#[cfg(feature = "metrics")]
#[test]
fn list_layered_equals_per_run() {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    for size in [ListSize::Rows200, ListSize::Rows2k] {
        let scene = ListScene::new(size);
        let (phases, runs) = (scene.phases(), 3 * scene.segments());
        let mut layered = SceneRun::with_grid(&shared, Box::new(scene.clone()), 0);
        let mut reference = SceneRun::with_grid(&shared, Box::new(scene), 0);
        reference.set_reference(true);
        let mut last = layered.pixels(&shared);
        for &phase in phases {
            for _ in 0..3 {
                let (a, b) = (layered.frame(phase), reference.frame(phase));
                assert!(a.draws <= 24 && b.draws == runs, "{} {}", a.draws, b.draws);
            }
            let (a, b) = (layered.pixels(&shared), reference.pixels(&shared));
            let differing =
                |p: &[u8], q: &[u8]| p.chunks(4).zip(q.chunks(4)).filter(|(x, y)| x != y).count();
            assert_eq!(
                differing(&a, &b),
                0,
                "{} rows, phase {}",
                size.rows(),
                phase.name()
            );
            if matches!(phase, Phase::FullTheme | Phase::FullScroll | Phase::Resize) {
                assert!(
                    differing(&a, &last) > 0,
                    "{} rows, phase {} changed nothing",
                    size.rows(),
                    phase.name()
                );
            }
            last = a;
        }
    }
}
