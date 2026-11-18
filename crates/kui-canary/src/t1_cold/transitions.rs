//! The bodies of RS-05's transitions. Setup runs outside the measured span;
//! each body measures exactly the transition through [`ColdProbe`].

use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use kui::component::AnyView;
use kui::render::{ShaderRegistry, UnifiedRenderer};
use kui::state::Observable;
use kui::text::TextSystem;
use kui::{
    DynView, HStack, LayoutModifiers, Reactive, ReactiveContext, SymbolDocument, SymbolView,
    TextView, VStack,
};

use super::harness::{ColdHarness, ColdRig};
use super::{COLD_SCALE, ColdProbe, ns};
use crate::gpu::{HeadlessGpu, TARGET_FORMAT, headless_gpu};
use crate::icons::icon_corpus;
use crate::report::ColdSample;
use crate::scene::{CanaryScene, ColdTransition, SceneConfig, SceneId};
use crate::scenes::build_scene;
use crate::weights::ReplicaWeights;

/// UI frames before a transition: mount, settle, warm.
const WARM_FRAMES: usize = 3;

/// RS-01, set up for an offscreen tier: the scene the window shows.
fn charts_scene(weights: &ReplicaWeights) -> Result<Arc<dyn CanaryScene>> {
    let scene =
        build_scene(SceneId::Rs01, SceneConfig::t1(weights.clone())).context("RS-01 is built")?;
    scene.setup();
    Ok(scene)
}

/// `UnifiedRenderer::new` on a fresh device: every pipeline it builds up
/// front (302-433 ms cold at `7a1aa154`, measured). The device and the text
/// system are opened first, outside the span. On an agent run the OS Metal
/// shader cache is warm, so the reading is a warm-cache lower bound; the
/// owner clears the cache for the cold number.
pub(super) fn cold_pipelines() -> Result<ColdSample> {
    let gpu = headless_gpu(false)?;
    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    Ok(build_pipelines(&gpu, text_system, &ShaderRegistry::new()))
}

/// The span of [`cold_pipelines`]: `UnifiedRenderer::new` on an open device.
/// It takes the device and the text system already open, so nothing the
/// caller does to open them can enter the reading.
pub(super) fn build_pipelines(
    gpu: &HeadlessGpu,
    text_system: Arc<Mutex<TextSystem>>,
    registry: &ShaderRegistry,
) -> ColdSample {
    // The headless device keeps wgpu's own uncaptured-error handler,
    // which panics, so no handler moves this count (as PixelRenderer). It
    // is made outside the span: a live device's count exists before any
    // renderer is built on it.
    let gpu_errors = kui::graphics::GpuErrorCount::default();
    let probe = ColdProbe::start(ColdTransition::ColdPipelines);
    let started = Instant::now();
    let renderer = UnifiedRenderer::new(
        Arc::clone(&gpu.device),
        Arc::clone(&gpu.queue),
        TARGET_FORMAT,
        text_system,
        registry,
        gpu_errors,
    );
    let render_ns = ns(started);
    drop(renderer);
    probe.finish(0, render_ns)
}

/// A window's first frame: the container is built around RS-01's root (the
/// Charts tab and its chrome) and runs its first UI frame and render. The
/// pipelines and the font database are ready, so this is the about 24 ms
/// CPU of the first frame (measured at `7a1aa154`), not the cold build.
/// PW3's target for it is "not visible to the user".
pub(super) fn first_charts_show(weights: &ReplicaWeights) -> Result<ColdSample> {
    let scene = charts_scene(weights)?;
    let factory = Arc::clone(&scene);
    Ok(show_first(ColdRig::new(), move || factory.root_blueprint()))
}

/// The span of [`first_charts_show`]: build the container around `root`
/// (which calls `root`), then its first UI frame and render. The rig is
/// opened by the caller, outside the span.
fn show_first(
    rig: ColdRig,
    root: impl FnOnce() -> Box<dyn AnyView> + Send + 'static,
) -> ColdSample {
    let probe = ColdProbe::start(ColdTransition::FirstChartsShow);
    let started = Instant::now();
    let mut cold = rig.mount(root);
    let mount_ns = ns(started);
    let (ui_ns, render_ns) = cold.frame(COLD_SCALE);
    probe.finish(mount_ns.saturating_add(ui_ns), render_ns)
}

/// The window moves from a scale-2 display to a scale-1 one: RS-01 is
/// warm at scale 2, then rendered once at scale 1, which re-rasterizes its
/// glyphs and icons at the new scale (5.5 ms at `7a1aa154`, measured). The
/// harness container is scale-agnostic (the scale lives in the renderer
/// until HA5 routes it through `FrameStep`), so the UI side is 0 here.
pub(super) fn dpi_2_to_1(weights: &ReplicaWeights) -> Result<ColdSample> {
    let scene = charts_scene(weights)?;
    let mut cold = warm_charts(&scene);
    Ok(rescale(&mut cold))
}

/// `scene`'s root mounted and warm at scale 2.
fn warm_charts(scene: &Arc<dyn CanaryScene>) -> ColdHarness {
    let factory = Arc::clone(scene);
    let mut cold = ColdRig::new().mount(move || factory.root_blueprint());
    for _ in 0..WARM_FRAMES {
        let _ = cold.frame(2.0);
    }
    cold
}

/// The span of [`dpi_2_to_1`]: one render of the warm recording at scale 1.
fn rescale(cold: &mut ColdHarness) -> ColdSample {
    let probe = ColdProbe::start(ColdTransition::Dpi2To1);
    let render_ns = cold.render(1.0);
    probe.finish(0, render_ns)
}

/// A body builder: a fresh tree on every rebuild.
type Body = Arc<dyn Fn() -> Box<dyn AnyView> + Send + Sync>;

/// Lines of the account ledger the icon panel sits below.
const LEDGER_LINES: usize = 12;
const LEDGER: [&str; 8] = [
    "Net liquidation 1,284,312.55 USD",
    "Buying power 2,568,625.10 USD",
    "Day P&L +12,480.33",
    "Open orders 14",
    "Margin used 38.2%",
    "Realized P&L +3,112.07",
    "Unrealized P&L -1,904.88",
    "Cash 412,090.00 USD",
];

fn ledger_body(lines: usize) -> Box<dyn AnyView> {
    let lines: Vec<Box<dyn AnyView>> = (0..lines)
        .map(|index| {
            Box::new(
                TextView::new(format!("{} #{index}", LEDGER[index % LEDGER.len()])).font_size(13.0),
            ) as Box<dyn AnyView>
        })
        .collect();
    Box::new(VStack::new(lines).spacing(4.0))
}

/// The root of a phase-switched transition: `before` until `phase` turns true, then `after`.
fn switch_root(
    phase: Observable<bool>,
    before: Body,
    after: Body,
) -> impl FnOnce() -> Box<dyn AnyView> + Send + 'static {
    move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let body = if ctx.read(&phase) { after() } else { before() };
            DynView::new(body)
        }))
    }
}

/// Warm `before`, switch, and measure the switch frame.
fn run_switch(transition: ColdTransition, before: Body, after: Body) -> ColdSample {
    let (mut cold, phase) = warm_switch(before, after);
    measure_switch(transition, &mut cold, &phase)
}

/// Mount the switch with `phase` false and run the warm frames, which show
/// `before` alone.
fn warm_switch(before: Body, after: Body) -> (ColdHarness, Observable<bool>) {
    let phase = Observable::new(false);
    let mut cold = ColdRig::new().mount(switch_root(phase.clone(), before, after));
    for _ in 0..WARM_FRAMES {
        let _ = cold.frame(COLD_SCALE);
    }
    (cold, phase)
}

/// Turn `phase` true and measure the next frame, the first to show `after`.
fn measure_switch(
    transition: ColdTransition,
    cold: &mut ColdHarness,
    phase: &Observable<bool>,
) -> ColdSample {
    phase.set(true);
    let probe = ColdProbe::start(transition);
    let (ui_ns, render_ns) = cold.frame(COLD_SCALE);
    probe.finish(ui_ns, render_ns)
}

/// The first bold line and the first italic line: two first measures in
/// faces the font system has not matched yet (font match 5-9 ms, first bold
/// layout 9.0-16.2 ms at `7a1aa154`, measured). The regular line before is
/// one line, so a warm switch costs little (target: ≤ 0.1 ms per first
/// measure, so ≤ 0.2 ms for this frame).
pub(super) fn first_bold_italic() -> ColdSample {
    let (before, after) = bold_italic_bodies();
    run_switch(ColdTransition::FirstBoldItalic, before, after)
}

/// One regular ledger line, then that line with a bold line and an italic
/// line below it.
fn bold_italic_bodies() -> (Body, Body) {
    (
        Arc::new(|| ledger_body(1)),
        Arc::new(|| {
            Box::new(
                VStack::new((
                    DynView::new(ledger_body(1)),
                    TextView::new("Session summary").font_size(13.0).bold(),
                    TextView::new("Prices delayed by 15 minutes")
                        .font_size(13.0)
                        .italic(),
                ))
                .spacing(4.0),
            )
        }),
    )
}

fn icon_modal_body(icons: Arc<Vec<Arc<SymbolDocument>>>) -> Body {
    Arc::new(move || {
        let rows: Vec<Box<dyn AnyView>> = icons
            .chunks(8)
            .map(|row| {
                let cells: Vec<Box<dyn AnyView>> = row
                    .iter()
                    .map(|icon| {
                        Box::new(SymbolView::new(Arc::clone(icon)).size(16.0, 16.0))
                            as Box<dyn AnyView>
                    })
                    .collect();
                Box::new(HStack::new(cells).spacing(10.0)) as Box<dyn AnyView>
            })
            .collect();
        Box::new(
            VStack::new((
                DynView::new(ledger_body(LEDGER_LINES)),
                TextView::new("Indicators").font_size(13.0),
                DynView::new(Box::new(VStack::new(rows).spacing(10.0)) as Box<dyn AnyView>),
            ))
            .spacing(8.0),
        )
    })
}

/// The first modal with 32 icons (6.0-6.2 ms at `7a1aa154`, measured;
/// target ≤ 3 ms), as a body switch: the ledger gains a 32-icon panel below
/// it, with no kui overlay layer taking part. The icons are parsed before
/// the span; their first raster is in the render.
pub(super) fn first_icon_modal() -> Result<ColdSample> {
    let (before, after) = icon_modal_bodies(Arc::new(icon_corpus()?));
    Ok(run_switch(ColdTransition::FirstIconModal, before, after))
}

/// The ledger, then the ledger with the icon panel below it.
fn icon_modal_bodies(icons: Arc<Vec<Arc<SymbolDocument>>>) -> (Body, Body) {
    (
        Arc::new(|| ledger_body(LEDGER_LINES)),
        icon_modal_body(icons),
    )
}

/// The `n`th of 20,480 distinct CJK Unified Ideographs (U+4E00 to U+9DFF):
/// 7 is coprime with 0x5000, so `n < 0x5000` maps one to one.
fn cjk_char(n: usize) -> char {
    let offset = u32::try_from((n * 7) % 0x5000).expect("below 0x5000");
    char::from_u32(0x4E00 + offset).expect("a CJK Unified Ideograph")
}

/// Four new ideographs per string.
fn cjk_string(index: usize) -> String {
    (0..4).map(|k| cjk_char(index * 4 + k)).collect()
}

fn symbol_grid(strings: Vec<String>) -> Box<dyn AnyView> {
    let rows: Vec<Box<dyn AnyView>> = strings
        .chunks(10)
        .map(|row| {
            let cells: Vec<Box<dyn AnyView>> = row
                .iter()
                .map(|text| {
                    Box::new(
                        TextView::new(text.clone())
                            .font_size(12.0)
                            .frame_width(110.0),
                    ) as Box<dyn AnyView>
                })
                .collect();
            Box::new(HStack::new(cells)) as Box<dyn AnyView>
        })
        .collect();
    Box::new(VStack::new(rows).spacing(2.0))
}

/// A symbol switch to a CJK symbol: `transition_strings` (300) Latin strings
/// give way to as many new CJK strings, which need a fallback face and new
/// glyphs (5.8-6.2 ms at `7a1aa154`, measured; target ≤ 6.5 ms quiet).
pub(super) fn cjk_symbol_switch(weights: &ReplicaWeights) -> ColdSample {
    let (before, after) = cjk_bodies(weights.transition_strings);
    run_switch(ColdTransition::CjkSymbolSwitch, before, after)
}

/// `count` Latin symbol strings, then as many new CJK strings.
fn cjk_bodies(count: usize) -> (Body, Body) {
    (
        Arc::new(move || symbol_grid((0..count).map(|index| format!("AAPL {index:03}")).collect())),
        Arc::new(move || symbol_grid((0..count).map(cjk_string).collect())),
    )
}

/// Ideographs per wall row, and rows per wall.
const WALL_SIDE: usize = 20;
/// New glyphs per atlas-growth step, the steps, and their size. 36 px
/// logical is 72 px at scale 2, so one wall fills about 1.8 M atlas pixels.
/// The glyph atlas is 1024 wide and doubles in height up to 4096: the warm
/// wall grows it to 2048, step 1 grows it to 4096, and from then on a step
/// whose wall does not fit beside the last one repacks the atlas with its
/// own glyphs alone (measured: a probe of these walls read the atlas's size
/// and glyph count after every step).
const ATLAS_GLYPHS: usize = WALL_SIDE * WALL_SIDE;
const ATLAS_STEPS: usize = 12;
const ATLAS_FONT_SIZE: f32 = 36.0;

/// Row `row` of `step`'s wall: ideographs no other row or step shows.
fn wall_line(step: usize, row: usize) -> String {
    (0..WALL_SIDE)
        .map(|column| cjk_char(step * ATLAS_GLYPHS + row * WALL_SIDE + column))
        .collect()
}

/// A 20 x 20 wall of new ideographs for `step`.
fn glyph_wall(step: usize) -> Box<dyn AnyView> {
    let rows: Vec<Box<dyn AnyView>> = (0..WALL_SIDE)
        .map(|row| {
            Box::new(TextView::new(wall_line(step, row)).font_size(ATLAS_FONT_SIZE))
                as Box<dyn AnyView>
        })
        .collect();
    Box::new(VStack::new(rows))
}

/// Warm `wall(0)`, then show `wall(1)` to `wall(ATLAS_STEPS)`, one per
/// frame: one sample per step, each logged at info level.
fn grow_atlas(wall: impl Fn(usize) -> Box<dyn AnyView> + Send + 'static) -> Vec<ColdSample> {
    let step = Observable::new(0_usize);
    let watched = step.clone();
    let mut cold = ColdRig::new().mount(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new(wall(ctx.read(&watched)))
        })) as Box<dyn AnyView>
    });
    for _ in 0..WARM_FRAMES {
        let _ = cold.frame(COLD_SCALE);
    }
    let mut samples = Vec::with_capacity(ATLAS_STEPS);
    for next in 1..=ATLAS_STEPS {
        step.set(next);
        let probe = ColdProbe::start(ColdTransition::AtlasGrowth);
        let (ui_ns, render_ns) = cold.frame(COLD_SCALE);
        samples.push(probe.finish(ui_ns, render_ns));
        tracing::info!(step = next, ui_ns, render_ns, "RS-05 atlas growth step");
    }
    samples
}

/// The step with the longest critical path; the earliest of a tie.
fn worst_step(steps: &[ColdSample]) -> Option<ColdSample> {
    steps.iter().copied().reduce(|kept, sample| {
        if sample.total_ns > kept.total_ns {
            sample
        } else {
            kept
        }
    })
}

/// Atlas growth 1024 → 2048 → 4096 (about +1 ms per growth at
/// `7a1aa154`, measured; target ≤ 1 ms and no stranding). Each of 12 steps
/// shows 400 glyphs never rasterized before, and one of them grows the
/// atlas while the others fill or repack it; the sample is the step with
/// the worst critical path, so it bounds the growth cost from above. Every
/// step is logged at info level for the reproduce-first record.
pub(super) fn atlas_growth() -> ColdSample {
    worst_step(&grow_atlas(glyph_wall)).expect("ATLAS_STEPS is positive")
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Duration;

    use kui::style::{FontStyle, FontWeight};
    use kui_test::PrimitiveSnapshot;

    use super::*;
    use crate::icons::{ICON_COUNT, icon_corpus};
    use crate::weights::ReplicaWeights;

    /// What the warm frames of `bodies` draw, then what its switch frame draws.
    fn switch_snapshots(
        transition: ColdTransition,
        (before, after): (Body, Body),
    ) -> (PrimitiveSnapshot, PrimitiveSnapshot) {
        let (mut cold, phase) = warm_switch(before, after);
        let warm = cold.harness_mut().snapshot();
        let _ = measure_switch(transition, &mut cold, &phase);
        (warm, cold.harness_mut().snapshot())
    }

    fn is_cjk(text: &str) -> bool {
        !text.is_empty() && text.chars().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
    }

    #[test]
    fn first_charts_show_times_the_mount_and_the_first_frame() {
        let sample = first_charts_show(&ReplicaWeights::default()).expect("RS-01 shows");
        assert_eq!(sample.transition, ColdTransition::FirstChartsShow);
        assert!(sample.ui_ns > 0 && sample.render_ns > 0, "{sample:?}");
        assert_eq!(sample.total_ns, sample.ui_ns + sample.render_ns);
    }

    #[test]
    fn the_first_show_span_holds_the_container_build() {
        // The container calls its root factory while it is built, so a
        // factory that takes `ROOT_BUILD` shows that time in the UI side.
        const ROOT_BUILD: Duration = Duration::from_millis(50);
        let sample = show_first(ColdRig::new(), || {
            std::thread::sleep(ROOT_BUILD);
            Box::new(VStack::new(Vec::<Box<dyn AnyView>>::new()))
        });
        assert_eq!(sample.transition, ColdTransition::FirstChartsShow);
        assert!(
            u128::from(sample.ui_ns) >= ROOT_BUILD.as_nanos(),
            "the build of the container is outside the span: {sample:?}"
        );
    }

    #[test]
    fn dpi_2_to_1_times_one_render_at_the_new_scale() {
        let sample = dpi_2_to_1(&ReplicaWeights::default()).expect("RS-01 renders");
        assert_eq!(sample.transition, ColdTransition::Dpi2To1);
        assert_eq!(sample.ui_ns, 0, "the container is scale-agnostic until HA5");
        assert!(sample.render_ns > 0);
    }

    #[test]
    fn dpi_2_to_1_renders_the_warm_recording_at_scale_1() {
        let scene = charts_scene(&ReplicaWeights::default()).expect("RS-01 is built");
        let mut cold = warm_charts(&scene);
        assert_eq!(cold.target_size(), (3024, 1964), "warm at scale 2");
        let sample = rescale(&mut cold);
        assert_eq!(sample.transition, ColdTransition::Dpi2To1);
        assert_eq!(
            cold.target_size(),
            (1512, 982),
            "the span renders at scale 1"
        );
    }

    #[test]
    fn first_bold_italic_measures_the_switch_frame() {
        let sample = first_bold_italic();
        assert_eq!(sample.transition, ColdTransition::FirstBoldItalic);
        assert!(sample.ui_ns > 0 && sample.render_ns > 0, "{sample:?}");
        // The warm frames matched the default and the regular style; the
        // switch frame's UI half matches bold and italic once each
        // (computed). The render half is not asserted: it shapes through
        // the UI half's text system, which has matched both by then.
        assert_eq!(sample.ui_thread_scans, 2, "{sample:?}");
        assert_eq!(sample.frame_path_compiles, 0, "{sample:?}");
    }

    #[test]
    fn the_switch_frame_is_the_first_to_build_the_after_body() {
        // `after` takes `AFTER_BUILD` to build, so the measured frame's UI
        // side holds that time only if that frame is the one that builds it.
        const AFTER_BUILD: Duration = Duration::from_millis(50);
        let built = Arc::new(Mutex::new(Vec::new()));
        let (before_log, after_log) = (Arc::clone(&built), Arc::clone(&built));
        let (mut cold, phase) = warm_switch(
            Arc::new(move || {
                before_log.lock().expect("the build log").push("before");
                ledger_body(1)
            }),
            Arc::new(move || {
                after_log.lock().expect("the build log").push("after");
                std::thread::sleep(AFTER_BUILD);
                ledger_body(2)
            }),
        );
        let warm = built.lock().expect("the build log").clone();
        assert!(
            !warm.is_empty() && warm.iter().all(|body| *body == "before"),
            "the warm frames show `before` alone: {warm:?}"
        );
        let sample = measure_switch(ColdTransition::FirstBoldItalic, &mut cold, &phase);
        assert_eq!(sample.transition, ColdTransition::FirstBoldItalic);
        assert_eq!(
            built.lock().expect("the build log")[warm.len()..],
            ["after"],
            "the switch builds `after` once"
        );
        assert!(
            u128::from(sample.ui_ns) >= AFTER_BUILD.as_nanos(),
            "the measured frame is not the one that builds `after`: {sample:?}"
        );
    }

    #[test]
    fn the_font_switch_draws_one_bold_and_one_italic_line() {
        let (warm, switched) =
            switch_snapshots(ColdTransition::FirstBoldItalic, bold_italic_bodies());
        let faces = |snapshot: &PrimitiveSnapshot| -> Vec<(FontWeight, FontStyle)> {
            snapshot
                .text_primitives()
                .iter()
                .map(|text| (text.style.shape.weight, text.style.shape.style))
                .collect()
        };
        assert_eq!(
            faces(&warm),
            [(FontWeight::Normal, FontStyle::Normal)],
            "one regular line before the switch"
        );
        assert_eq!(
            faces(&switched),
            [
                (FontWeight::Normal, FontStyle::Normal),
                (FontWeight::Bold, FontStyle::Normal),
                (FontWeight::Normal, FontStyle::Italic),
            ],
            "the switch frame adds one bold and one italic line"
        );
    }

    #[test]
    fn the_icon_modal_draws_its_32_icons_in_the_switch_frame() {
        let icons = Arc::new(icon_corpus().expect("the corpus parses"));
        let (warm, switched) =
            switch_snapshots(ColdTransition::FirstIconModal, icon_modal_bodies(icons));
        assert!(
            warm.static_graphics().is_empty(),
            "the warm ledger draws no icon"
        );
        let documents: HashSet<u64> = switched
            .static_graphics()
            .iter()
            .map(|graphic| graphic.document.id())
            .collect();
        assert_eq!(
            (switched.static_graphics().len(), documents.len()),
            (ICON_COUNT, ICON_COUNT),
            "the switch frame draws 32 distinct icons, so its render rasterizes 32"
        );
        let sample = first_icon_modal().expect("the modal shows");
        assert_eq!(sample.transition, ColdTransition::FirstIconModal);
        assert!(sample.render_ns > 0);
    }

    #[test]
    fn the_cjk_switch_shows_new_strings() {
        let weights = ReplicaWeights::default();
        let count = weights.transition_strings;
        let (warm, switched) = switch_snapshots(ColdTransition::CjkSymbolSwitch, cjk_bodies(count));
        let latin = warm.texts();
        assert_eq!(latin.len(), count, "the warm grid shows every string");
        assert!(
            latin.iter().all(|text| text.is_ascii()),
            "the warm grid is Latin: {latin:?}"
        );
        let shown = switched.texts();
        assert_eq!(shown.len(), count, "the switch frame shows every string");
        assert!(
            shown.iter().all(|text| is_cjk(text)),
            "every string is CJK, so the switch needs a fallback face"
        );
        assert_eq!(
            shown.iter().collect::<HashSet<_>>().len(),
            count,
            "every string is new"
        );
        let sample = cjk_symbol_switch(&weights);
        assert_eq!(sample.transition, ColdTransition::CjkSymbolSwitch);
        assert!(sample.ui_ns > 0 && sample.render_ns > 0, "{sample:?}");
    }

    #[test]
    fn cjk_chars_are_distinct_unified_ideographs() {
        let chars: HashSet<char> = (0..0x5000).map(cjk_char).collect();
        assert_eq!(chars.len(), 0x5000);
        assert!(chars.iter().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(c)));
    }

    #[test]
    fn a_glyph_wall_draws_its_rows_at_the_atlas_size() {
        let mut cold = ColdRig::new().mount(|| glyph_wall(1));
        let _ = cold.frame(COLD_SCALE);
        let rows: Vec<(String, f32)> = cold
            .harness_mut()
            .snapshot()
            .text_primitives()
            .iter()
            .map(|text| (text.content.to_string(), text.style.font_size))
            .collect();
        let wall: Vec<(String, f32)> = (0..WALL_SIDE)
            .map(|row| (wall_line(1, row), ATLAS_FONT_SIZE))
            .collect();
        assert_eq!(rows, wall, "every row of the wall, at the atlas size");
    }

    #[test]
    fn atlas_growth_keeps_the_worst_step() {
        let step = |ui_ns, render_ns| {
            ColdProbe::start(ColdTransition::AtlasGrowth).finish(ui_ns, render_ns)
        };
        assert_eq!(
            worst_step(&[step(2, 3), step(4, 5), step(9, 0), step(1, 2)]),
            Some(step(4, 5)),
            "the longest critical path (the earliest of a tie), not the last step"
        );
        let sample = atlas_growth();
        assert_eq!(sample.transition, ColdTransition::AtlasGrowth);
        assert!(sample.render_ns > 0);
        assert_eq!(sample.total_ns, sample.ui_ns + sample.render_ns);
        let mut glyphs = HashSet::new();
        for step in 0..=ATLAS_STEPS {
            for row in 0..WALL_SIDE {
                glyphs.extend(wall_line(step, row).chars());
            }
        }
        assert_eq!(
            glyphs.len(),
            (ATLAS_STEPS + 1) * ATLAS_GLYPHS,
            "every step's glyphs are new"
        );
    }

    #[test]
    fn each_atlas_step_frames_its_own_wall() {
        let built = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&built);
        let steps = grow_atlas(move |step| {
            recorded.lock().expect("the record").push(step);
            glyph_wall(step)
        });
        assert_eq!(steps.len(), ATLAS_STEPS, "one sample per step");
        assert!(
            steps
                .iter()
                .all(|step| step.transition == ColdTransition::AtlasGrowth && step.render_ns > 0),
            "{steps:?}"
        );
        let mut walls = built.lock().expect("the record").clone();
        walls.dedup();
        assert_eq!(
            walls,
            (0..=ATLAS_STEPS).collect::<Vec<_>>(),
            "the warm wall, then one new wall per step, each set before its frame"
        );
    }
}
