//! Scene trait — abstracts the workload driven by either the offscreen
//! or windowed frame driver.
//!
//! A scene owns its mutable state (Observables, AnimationControllers,
//! raw counters) behind interior mutability so its `root_blueprint` and
//! `tick` methods can take `&self`.
//!
//! The trait is intentionally minimal: it answers the three questions
//! both drivers need — what's the canonical window size, how do we
//! produce one retained root blueprint, and how does external
//! frame-stepping mutate scene state.

use std::sync::Arc;

use kui::component::AnyView;

/// A bench workload that builds a kui view tree and (optionally) mutates
/// state per frame.
///
/// Implementors live in `crates/kui-perf-harness/src/scenes/`. New
/// scenes need only be registered in [`crate::scene::all_scenes`] so the
/// CLI `--scene NAME` flag can find them.
pub trait Scene: Send + Sync + 'static {
    /// Stable scene identifier — used by `--scene NAME` and in the JSON
    /// output. Lowercase + underscores; matches the file stem in
    /// `scenes/`.
    fn name(&self) -> &'static str;

    /// Logical viewport size in (width, height) pixels. Default
    /// 1200×800 matches the existing `chart_grid_stress` workload.
    fn size(&self) -> (f32, f32) {
        (1200.0, 800.0)
    }

    /// Device-pixel scale factor. Default 1.0 (no HiDPI) matches the
    /// criterion-bench harness so cross-comparison stays honest.
    fn scale_factor(&self) -> f32 {
        1.0
    }

    /// Whether the offscreen driver installs kui-test's bundled font: a
    /// text measurer in the environment, sharing one font system with the
    /// pixel renderer, as production shares one between layout and render.
    ///
    /// Default `false`: without it layout estimates text and the renderer
    /// shapes against host fonts on its own font system. Text scenes
    /// (`text_lock_churn`) need `true` to measure layout shaping and the
    /// shared text lock. The windowed driver ignores it.
    fn deterministic_font(&self) -> bool {
        false
    }

    /// Build the retained root blueprint. Called exactly once by a driver.
    ///
    /// Tick-dependent descriptions belong in narrow
    /// [`kui::Reactive::scope`] boundaries inside this blueprint. Keeping
    /// those subscriptions below the root preserves the production
    /// once-called factory contract and makes the benchmark measure exact
    /// invalidation rather than implicit whole-tree rebuilding.
    fn root_blueprint(&self) -> Box<dyn AnyView>;

    /// External frame-stepping hook — called once per frame by the
    /// driver after the previous frame has been rendered, before the
    /// next rebuild kicks off.
    ///
    /// Default no-op so scenes that are reactive solely via Observables
    /// driven by background threads (e.g. chart_grid_stress) don't have
    /// to implement it. Scenes that step deterministically per-frame
    /// (e.g. realistic_dashboard's tween-pumping observables) override.
    fn tick(&self, _frame: u64) {}

    /// Lifecycle: called once before the harness is built. Use for
    /// expensive sync work that must complete before the first
    /// `root_blueprint` call — e.g. acquiring a JWT against an auth
    /// server, building an AppContext + WindowContext for a
    /// workspace, materializing fixture data.
    ///
    /// Default: no-op.
    ///
    /// Scenes that need to stash AppContext-like state should hold
    /// it behind interior mutability (`parking_lot::Mutex<Option<T>>`,
    /// `OnceLock<T>`) so `&self` works for the rest of the trait.
    fn setup(&self) {}

    /// Lifecycle: called after the driver's warmup
    /// `pump_until_idle()` returns and before the first measured
    /// frame. Use for "kick the workload" actions that depend on a
    /// quiescent post-mount harness — e.g. `add_widget` to mount a
    /// chart tab, `start_replay_at` to anchor a replay, dispatching
    /// a focus event to a text field.
    ///
    /// Default: no-op. The driver passes the live `&mut Harness`
    /// so scenes can issue any harness API call.
    fn after_warmup(&self, _harness: &mut kui_test::Harness) {}

    /// Per-frame scripted input hook. Called by the driver at the
    /// start of each frame — before `tick(frame)`, `advance_time`,
    /// or `pump_timed` run — so the input lands in the frame whose
    /// metrics will then be captured. The scene reads `frame` to
    /// decide which (if any) input event to dispatch this frame.
    ///
    /// Default: no-op. Scenes use this to script
    /// scroll/click/key events that simulate user interactions
    /// (e.g. pan the scrub bar between frames 220 and 240).
    fn drive_input(&self, _harness: &mut kui_test::Harness, _frame: u64) {}
}

/// Returns every scene known to the harness, keyed by `name()`.
///
/// The CLI `--scene` flag does a lookup against this map; the JSON
/// output embeds the same key so a downstream `cargo perfcheck app`
/// run can gate on the right baseline entry.
pub fn all_scenes() -> Vec<Arc<dyn Scene>> {
    vec![
        Arc::new(crate::scenes::realistic_dashboard::RealisticDashboardScene::new()),
        Arc::new(crate::scenes::chart_grid_stress::ChartGridStressScene::new()),
        Arc::new(crate::scenes::animated_boundary::AnimatedBoundaryScene::new()),
        Arc::new(crate::scenes::animated_boundary_heavy::AnimatedBoundaryHeavyScene::new()),
        Arc::new(crate::scenes::synthetic_input_demo::SyntheticInputDemoScene::new()),
        Arc::new(crate::scenes::single_chart_crosshair::SingleChartCrosshairScene::new()),
        Arc::new(crate::scenes::single_chart_crosshair::SingleChartRelayoutChurnScene::new()),
        Arc::new(crate::scenes::workspace_multipanel::WorkspaceMultipanelScene::new()),
        Arc::new(crate::scenes::text_lock_churn::TextLockChurnScene::one_x()),
        Arc::new(crate::scenes::text_lock_churn::TextLockChurnScene::two_x()),
    ]
}

/// Find a scene by `name()`. Used by both `--scene` (positional lookup)
/// and the error path that lists known scene names.
pub fn find_scene(name: &str) -> Option<Arc<dyn Scene>> {
    all_scenes().into_iter().find(|s| s.name() == name)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kui::component::primitives::TextView;
    use kui::state::Observable;
    use kui::{Reactive, ReactiveContext};

    use super::*;

    struct CountingScene {
        root_runs: Arc<AtomicUsize>,
        tick: Observable<u64>,
    }

    impl Scene for CountingScene {
        fn name(&self) -> &'static str {
            "counting"
        }

        fn root_blueprint(&self) -> Box<dyn AnyView> {
            self.root_runs.fetch_add(1, Ordering::SeqCst);
            let tick = self.tick.clone();
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                TextView::new(format!("tick {}", ctx.read(&tick)))
            }))
        }

        fn tick(&self, frame: u64) {
            self.tick.set(frame);
        }
    }

    #[test]
    fn root_blueprint_runs_once_while_inner_scope_tracks_ticks() {
        let root_runs = Arc::new(AtomicUsize::new(0));
        let scene = Arc::new(CountingScene {
            root_runs: Arc::clone(&root_runs),
            tick: Observable::new(0),
        });
        let scene_for_root = Arc::clone(&scene);
        let mut harness = kui_test::Harness::legacy(move || scene_for_root.root_blueprint());
        harness.pump_until_idle();

        for frame in 1..=4 {
            scene.tick(frame);
            harness.pump_until_idle();
        }

        assert_eq!(root_runs.load(Ordering::SeqCst), 1);
        harness.snapshot().assert_contains_text("tick 4");
    }
}
