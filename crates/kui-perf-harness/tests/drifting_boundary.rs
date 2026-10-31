//! A `RepaintBoundary` under an animated translate is drawn where it is now,
//! whether the renderer replays its retained geometry or draws it uncached.
//!
//! A cache-hit boundary re-emits the primitives it captured, unchanged, and
//! carries its drift since the capture as the slice's `replay_delta`. The
//! renderer applies that delta on every path that draws the slice:
//!
//! - the replay of retained geometry (a boundary, once populated);
//! - the uncached draw of a boundary whose body is not geometry-cacheable;
//! - the uncached draw of a boundary whose population is deferred (V1-D18):
//!   one offered to a frame with too little of its render budget left to
//!   retain it.
//!
//! The scenes render offscreen through `kui_test::Harness`, which cannot set
//! a frame's render budget. Whether a boundary here is populated or deferred
//! is the renderer's to decide, on the wall clock, so no frame of these tests
//! is known to take one path. They check what every path must show: where
//! the boundary's edges are, how much of it is painted, and for the heavy
//! scene the whole frame, against its chart drawn with no boundary. The
//! deferred draw is pinned where the budget can be set, in the renderer's
//! own tests:
//! `a_deferred_drifting_boundary_is_drawn_at_its_current_position`, and the
//! deferred frames of `every_path_that_draws_a_boundary_slice_shows_the_same_pixels`
//! and of its tables for three and for four pipelines.

use std::sync::Arc;

use std::sync::atomic::{AtomicI32, Ordering};

use kui::CanvasView;
use kui::component::layout::HStack;
use kui::component::primitives::RectView;
use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, LayoutCtx, RebuildOutcome, View,
    VisualModifiers,
};
use kui::composites::RepaintBoundary;
use kui::environment::Environment;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use kui::reconciler::Reconciler;
use kui::render::RenderContext;
use kui::state::Observable;
use kui::style::Color;
use kui::{Reactive, ReactiveContext};
use kui_perf_harness::Scene;
use kui_perf_harness::scenes::animated_boundary::AnimatedBoundaryScene;
use kui_perf_harness::scenes::animated_boundary_heavy::AnimatedBoundaryHeavyScene;
use kui_perf_harness::scenes::chart_grid_stress::draw_chart_grid_pub;
use kui_perf_harness::scenes::helpers::{AnimatedTranslate, triangle_wave};

/// The tick at which the scenes' triangle wave has moved the boundary by
/// [`DRIFT_PX`].
const DRIFT_TICK: u64 = 50;
/// `triangle_wave(DRIFT_TICK, 200, 100.0)`.
const DRIFT_PX: u32 = 50;

/// The leftmost column of a `width` x `height` RGBA image holding any
/// painted pixel.
fn left_edge(rgba: &[u8], width: u32, height: u32) -> Option<u32> {
    (0..width).find(|&x| (0..height).any(|y| rgba[((y * width + x) * 4 + 3) as usize] != 0))
}

/// The scene's left edge once it has settled at its captured position, and
/// its left edge on the frame after it moved by [`DRIFT_PX`].
fn left_edge_before_and_after_the_drift(scene: Arc<dyn Scene>) -> (Option<u32>, Option<u32>) {
    let (width, height) = scene.size();
    let factory = Arc::clone(&scene);
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(width, height)
        .scale_factor(scene.scale_factor())
        .build(move || factory.root_blueprint());
    harness.pump_until_idle();
    // The capture, then cache-hit frames at the captured position: a
    // boundary that fits the budget populates its retained geometry here.
    let mut settled = harness.render_to_image();
    for _ in 0..4 {
        scene.tick(0);
        harness.pump_until_idle();
        settled = harness.render_to_image();
    }
    scene.tick(DRIFT_TICK);
    harness.pump_until_idle();
    let drifted = harness.render_to_image();
    (
        left_edge(settled.as_raw(), settled.width(), settled.height()),
        left_edge(drifted.as_raw(), drifted.width(), drifted.height()),
    )
}

fn assert_follows_its_translate(scene: Arc<dyn Scene>) {
    let name = scene.name();
    let (settled, drifted) = left_edge_before_and_after_the_drift(scene);
    assert!(settled.is_some(), "{name} paints something");
    assert_eq!(
        drifted,
        settled.map(|x| x + DRIFT_PX),
        "{name}: the boundary moved {DRIFT_PX} px to the right"
    );
}

/// About 125 primitives: the population fits the budget, so the drifted
/// frame is expected to replay retained geometry. The test cannot tell: it
/// checks the pixels, which every path that draws the slice must produce.
#[test]
fn a_small_animated_boundary_follows_its_translate() {
    assert_follows_its_translate(Arc::new(AnimatedBoundaryScene::new()));
}

/// About 3,840 primitives in more than 3,000 retained segments, of three
/// pipelines. A frame with room in its render budget retains them, the
/// frames after it replay them, and from the fourth replay on the boundary is
/// composited from its raster snapshot; a frame without room draws it
/// uncached. Which frame retains them is decided on the wall clock, so the
/// settled frame and the drifted one are not always drawn by the same path.
/// The boundary's left edge is the same on each of them.
#[test]
fn a_boundary_of_thousands_of_segments_follows_its_translate() {
    assert_follows_its_translate(Arc::new(AnimatedBoundaryHeavyScene::new()));
}

/// The chart of [`AnimatedBoundaryHeavyScene`] under the same translate, with
/// no boundary around it.
struct BareHeavyChartScene {
    tick: Observable<u64>,
    inner: CanvasView,
}

impl BareHeavyChartScene {
    fn new() -> Self {
        Self {
            tick: Observable::new(0),
            inner: CanvasView::new(|ctx, size| draw_chart_grid_pub(ctx, size, 0.0)),
        }
    }
}

impl Scene for BareHeavyChartScene {
    fn name(&self) -> &'static str {
        "bare_heavy_chart"
    }

    fn size(&self) -> (f32, f32) {
        AnimatedBoundaryHeavyScene::new().size()
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let tick = self.tick.clone();
        let inner = self.inner.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let tx = triangle_wave(ctx.read(&tick), 200, 100.0);
            AnimatedTranslate {
                translate: (tx, 0.0),
                child: inner.clone(),
            }
        }))
    }

    fn tick(&self, frame: u64) {
        self.tick.set(frame);
    }
}

/// How many pixels of two RGBA images of one size differ, and how many of
/// those by more than one step of a channel.
fn pixels_apart(got: &[u8], want: &[u8]) -> (usize, usize) {
    assert_eq!(got.len(), want.len(), "the frames are of one size");
    let apart = |beyond: u8| {
        got.chunks_exact(4)
            .zip(want.chunks_exact(4))
            .filter(|(got, want)| got.iter().zip(*want).any(|(g, w)| g.abs_diff(*w) > beyond))
            .count()
    };
    (apart(0), apart(1))
}

/// Every frame of the heavy scene shows its chart as a frame with no
/// boundary draws it, whichever path drew the boundary: uncached, from its
/// retained geometry, or from its raster snapshot. No frame is known to take
/// one of them here, so every frame is held to the same picture: six at
/// rest, which reach the snapshot when the first one populates, then the
/// chart moved by [`DRIFT_PX`], by one pixel more, and back.
///
/// The chart's paint bounds lie between pixels: its gridlines are one pixel
/// wide along whole coordinates. A snapshot drawn from those bounds as they
/// are shows the chart half a pixel off and blurred, in every frame from the
/// fifth on: almost half the frame's pixels differ, by up to 217 of 255.
///
/// The frames are compared to within one step of a channel, and all but one
/// pixel in a hundred exactly. Two draws of the chart's antialiased edges do
/// not always round a channel the same way. Measured in three runs, of the
/// frame's 960,000 pixels: 31 to 45 were one step off while the boundary
/// drew its geometry, 177 to 921 while it was composited from its snapshot,
/// and none was off by more.
#[test]
fn a_boundary_of_thousands_of_segments_shows_its_chart_as_drawn_with_no_boundary() {
    let build = |scene: Arc<dyn Scene>| {
        let (width, height) = scene.size();
        let factory = Arc::clone(&scene);
        let mut harness = kui_test::Harness::builder()
            .legacy_pump()
            .size(width, height)
            .scale_factor(scene.scale_factor())
            .build(move || factory.root_blueprint());
        harness.pump_until_idle();
        (scene, harness)
    };
    let (bare, mut bare_harness) = build(Arc::new(BareHeavyChartScene::new()));
    let (bounded, mut bounded_harness) = build(Arc::new(AnimatedBoundaryHeavyScene::new()));

    let ticks = [0, 0, 0, 0, 0, 0, DRIFT_TICK, DRIFT_TICK, DRIFT_TICK + 1, 0];
    let mut edges = Vec::with_capacity(ticks.len());
    let mut failures = Vec::new();
    for (frame, tick) in ticks.into_iter().enumerate() {
        if frame > 0 {
            for (scene, harness) in [(&bare, &mut bare_harness), (&bounded, &mut bounded_harness)] {
                scene.tick(tick);
                harness.pump_until_idle();
            }
        }
        let want = bare_harness.render_to_image();
        let got = bounded_harness.render_to_image();
        edges.push(left_edge(want.as_raw(), want.width(), want.height()));
        let (apart, beyond_a_step) = pixels_apart(got.as_raw(), want.as_raw());
        let pixels = want.as_raw().len() / 4;
        if beyond_a_step > 0 || apart > pixels / 100 {
            failures.push(format!(
                "frame {frame} at tick {tick}: {apart} of {pixels} pixels differ from the chart \
                 with no boundary, {beyond_a_step} of them by more than a step"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    assert!(edges[0].is_some(), "the chart paints something");
    assert_eq!(
        edges[6],
        edges[0].map(|x| x + DRIFT_PX),
        "the chart with no boundary moved too: {edges:?}"
    );
}

/// A boundary whose body holds a clip group, which the renderer never
/// geometry-caches.
struct ClippedContentScene {
    tick: Observable<u64>,
    inner: CanvasView,
}

impl ClippedContentScene {
    fn new() -> Self {
        Self {
            tick: Observable::new(0),
            inner: CanvasView::new(|ctx, _size| {
                ctx.fill_rect(Rect::from_xywh(10.0, 10.0, 40.0, 40.0), Color::RED);
                ctx.with_clip(Rect::from_xywh(10.0, 60.0, 40.0, 40.0), |ctx| {
                    ctx.fill_rect(Rect::from_xywh(10.0, 60.0, 40.0, 40.0), Color::BLUE);
                });
            }),
        }
    }
}

impl Scene for ClippedContentScene {
    fn name(&self) -> &'static str {
        "clipped_content_boundary"
    }

    fn size(&self) -> (f32, f32) {
        (300.0, 200.0)
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let tick = self.tick.clone();
        let inner = self.inner.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let tx = triangle_wave(ctx.read(&tick), 200, 100.0);
            AnimatedTranslate {
                translate: (tx, 0.0),
                child: RepaintBoundary::new(inner.clone()),
            }
        }))
    }

    fn tick(&self, frame: u64) {
        self.tick.set(frame);
    }
}

#[test]
fn a_boundary_with_clipped_content_follows_its_translate() {
    assert_follows_its_translate(Arc::new(ClippedContentScene::new()));
}

/// A boundary whose WHOLE content is one clip group: `rects` blue rects, all
/// drawn inside one `with_clip`.
struct OnlyClippedContentScene {
    tick: Observable<u64>,
    inner: CanvasView,
}

impl OnlyClippedContentScene {
    fn new(rects: usize) -> Self {
        Self {
            tick: Observable::new(0),
            inner: CanvasView::new(move |ctx, _size| {
                ctx.with_clip(Rect::from_xywh(10.0, 60.0, 40.0, 40.0), |ctx| {
                    for _ in 0..rects {
                        ctx.fill_rect(Rect::from_xywh(10.0, 60.0, 40.0, 40.0), Color::BLUE);
                    }
                });
            }),
        }
    }
}

impl Scene for OnlyClippedContentScene {
    fn name(&self) -> &'static str {
        "only_clipped_content_boundary"
    }

    fn size(&self) -> (f32, f32) {
        (300.0, 200.0)
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let tick = self.tick.clone();
        let inner = self.inner.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let tx = triangle_wave(ctx.read(&tick), 200, 100.0);
            AnimatedTranslate {
                translate: (tx, 0.0),
                child: RepaintBoundary::new(inner.clone()),
            }
        }))
    }

    fn tick(&self, frame: u64) {
        self.tick.set(frame);
    }
}

/// How many pixels of a `width` x `height` RGBA image are painted.
fn painted(rgba: &[u8], width: u32, height: u32) -> usize {
    (0..width * height)
        .filter(|i| rgba[(i * 4 + 3) as usize] != 0)
        .count()
}

/// A boundary whose whole content is one clip group moves with its
/// translate: the clip moves with the content it cuts (PF-8). The renderer
/// reads a slice that is one clip group as a boundary recorded under a clip
/// (audit C-020) and keeps that clip in place. For a root-level boundary
/// the group is content, and when the clip stayed behind the boundary
/// painted nothing at all once it had moved by its own width.
///
/// Three frames are rendered at the drifted position, so the boundary is
/// seen while its retained geometry is populated and while it is replayed.
#[test]
fn a_boundary_that_is_one_clip_group_follows_its_translate() {
    let mut failures = Vec::new();
    for (label, rects, settle_frames) in [
        ("one rect, populated before the drift", 1_usize, 4_usize),
        ("one rect, drifting from its first hit", 1, 0),
        (
            "600 rects, populated before the drift if the budget allows",
            600,
            4,
        ),
    ] {
        let scene: Arc<dyn Scene> = Arc::new(OnlyClippedContentScene::new(rects));
        let (width, height) = scene.size();
        let factory = Arc::clone(&scene);
        let mut harness = kui_test::Harness::builder()
            .legacy_pump()
            .size(width, height)
            .scale_factor(scene.scale_factor())
            .build(move || factory.root_blueprint());
        harness.pump_until_idle();
        let mut settled = harness.render_to_image();
        for _ in 0..settle_frames {
            scene.tick(0);
            harness.pump_until_idle();
            settled = harness.render_to_image();
        }
        let settled_edge = left_edge(settled.as_raw(), settled.width(), settled.height());
        let settled_pixels = painted(settled.as_raw(), settled.width(), settled.height());
        assert_eq!(settled_edge, Some(10), "{label}: the settled frame");
        assert_eq!(settled_pixels, 40 * 40, "{label}: the settled frame");

        for frame in 0..3 {
            scene.tick(DRIFT_TICK);
            harness.pump_until_idle();
            let image = harness.render_to_image();
            let edge = left_edge(image.as_raw(), image.width(), image.height());
            let pixels = painted(image.as_raw(), image.width(), image.height());
            if edge != Some(10 + DRIFT_PX) || pixels != settled_pixels {
                failures.push(format!(
                    "{label}: drifted frame {frame}: left edge {edge:?}, {pixels} painted \
                     pixels; expected left edge {:?}, {settled_pixels} painted pixels",
                    Some(10 + DRIFT_PX)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Moves its child to the right by an `x` it reads when it renders. A move
/// is then a new frame of the same tree, with no rebuild and no layout
/// under it: what an animated offset is, and what leaves a clean
/// `RepaintBoundary` below it valid.
struct SlidBy<C: View> {
    x: Arc<AtomicI32>,
    child: C,
}

impl<C: View> View for SlidBy<C> {
    type Element = SlidByElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        SlidByElement {
            id: ElementId::new(),
            x: Arc::clone(&self.x),
            child: self.child.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// A new source for `x` moves the child and leaves the tree's shape
    /// alone: a content change, merged with the child's own outcome. `C`
    /// fixes the child's element type, so the child slot always matches.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        element.dirty.clear_rebuild();
        let own = if Arc::ptr_eq(&element.x, &self.x) {
            RebuildOutcome::NoChange
        } else {
            element.x = Arc::clone(&self.x);
            RebuildOutcome::ContentChanged
        };
        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        assert!(matched, "a slide's child keeps the element type of `C`");
        own.merge(child_outcome)
    }
}

struct SlidByElement {
    id: ElementId,
    x: Arc<AtomicI32>,
    child: ElementNode,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

impl Element for SlidByElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let x = self.x.load(Ordering::Relaxed) as f32;
        ctx.push_transform(Transform2D::translate(x, 0.0));
        self.child.render(ctx, size);
        ctx.pop_transform();
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// A row of a 40x40 red square and a 40x40 blue one, 60 px apart: two
/// children of a real container, which draws each of them through
/// `Element::render_culled`.
fn red_and_blue_row() -> impl View {
    HStack::new((
        RectView::filled(Color::RED).size(40.0, 40.0),
        RectView::filled(Color::BLUE).size(40.0, 40.0),
    ))
    .spacing(60.0)
}

/// Whether an RGBA pixel is opaque and of one primary: `channel` 0 is red,
/// 2 is blue.
fn is_primary(pixel: &[u8], channel: usize) -> bool {
    pixel[3] > 200
        && pixel[channel] > 200
        && (0..3).all(|other| other == channel || pixel[other] < 50)
}

/// How many pixels of an RGBA image are red, and how many are blue.
fn red_and_blue_pixels(rgba: &[u8]) -> (usize, usize) {
    let count = |channel| {
        rgba.chunks_exact(4)
            .filter(|pixel| is_primary(pixel, channel))
            .count()
    };
    (count(0), count(2))
}

/// The leftmost column of a `width` x `height` RGBA image holding a red
/// pixel.
fn red_left_edge(rgba: &[u8], width: u32, height: u32) -> Option<u32> {
    (0..width).find(|&x| {
        (0..height).any(|y| {
            let at = ((y * width + x) * 4) as usize;
            is_primary(&rgba[at..at + 4], 0)
        })
    })
}

/// A drawer that slides in from off the window: a clean `RepaintBoundary`
/// around a row, in a 300 px window. It is captured while only its red
/// square is in the window. The blue one is past the edge and the
/// recorder's margin around it, where the row does not render its child at
/// all (`Element::render_culled`). The slide is a cache hit of that capture
/// under a `replay_delta`, so the capture must hold the blue square all the
/// same: nothing about the window is part of what keeps a capture valid
/// (review PF-17, the viewport sibling).
///
/// The frames go through the live `ViewContainer`, which gives the recorder
/// the window as its viewport, and each is compared with the same row drawn
/// with no boundary around it.
#[test]
fn a_boundary_that_slides_into_the_window_brings_its_children_with_it() {
    const WINDOW: (f32, f32) = (300.0, 100.0);

    // The row with no boundary, at rest: where the layout puts the squares.
    let bare_x = Arc::new(AtomicI32::new(0));
    let factory_x = Arc::clone(&bare_x);
    let mut bare = kui_test::Harness::builder()
        .legacy_pump()
        .size(WINDOW.0, WINDOW.1)
        .build(move || {
            Box::new(SlidBy {
                x: Arc::clone(&factory_x),
                child: red_and_blue_row(),
            })
        });
    bare.pump_until_idle();
    let at_rest = bare.render_to_image();
    assert_eq!(red_and_blue_pixels(at_rest.as_raw()), (40 * 40, 40 * 40));
    let red_at = red_left_edge(at_rest.as_raw(), at_rest.width(), at_rest.height())
        .expect("the red square is in view");

    // The red square against the window's right edge: the blue one starts
    // 60 px past the edge, beyond the recorder's 50 px margin.
    let out = WINDOW.0 as i32 - 40 - red_at as i32;
    bare_x.store(out, Ordering::Relaxed);
    let want_out = bare.render_to_image();
    assert_eq!(red_and_blue_pixels(want_out.as_raw()), (40 * 40, 0));

    let x = Arc::new(AtomicI32::new(out));
    let factory_x = Arc::clone(&x);
    let mut bounded = kui_test::Harness::builder()
        .legacy_pump()
        .size(WINDOW.0, WINDOW.1)
        .build(move || {
            Box::new(SlidBy {
                x: Arc::clone(&factory_x),
                child: red_and_blue_row().repaint_boundary(),
            })
        });
    bounded.pump_until_idle();
    // The capture if no frame has made it yet, then cache hits where it was
    // captured: the boundary's retained geometry is populated and replayed.
    let mut capture = None;
    for frame in 0..3 {
        let (_, _, slices) = bounded.render_owned_recording();
        let [slice] = slices.as_slice() else {
            panic!("frame {frame} before the slide: one boundary, one slice: {slices:?}");
        };
        assert_eq!(*capture.get_or_insert(slice.capture_id), slice.capture_id);
        let image = bounded.render_to_image();
        assert!(
            image.as_raw() == want_out.as_raw(),
            "frame {frame} before the slide: {:?} red and blue pixels",
            red_and_blue_pixels(image.as_raw())
        );
    }

    // The slide, and then the drawer at rest: the last frames are composited
    // from the boundary's raster snapshot.
    for (frame, at) in [out / 2, 0, 0, 0, 0, 0].into_iter().enumerate() {
        x.store(at, Ordering::Relaxed);
        bare_x.store(at, Ordering::Relaxed);
        let (_, _, slices) = bounded.render_owned_recording();
        assert!(
            matches!(
                slices.as_slice(),
                [slice] if slice.cache_hit
                    && Some(slice.capture_id) == capture
                    && slice.replay_delta.is_some()
            ),
            "frame {frame} at {at}: the slide replays the capture under a delta, it \
             does not render the row again: {slices:?}"
        );
        let image = bounded.render_to_image();
        let want = bare.render_to_image();
        if at == 0 {
            assert_eq!(red_and_blue_pixels(want.as_raw()), (40 * 40, 40 * 40));
        }
        assert!(
            image.as_raw() == want.as_raw(),
            "frame {frame} at {at}: {:?} red and blue pixels, {:?} with no boundary",
            red_and_blue_pixels(image.as_raw()),
            red_and_blue_pixels(want.as_raw())
        );
    }
}

/// What a rebuild of a [`SlidBy`] reports, from a fresh element, and whether
/// it hands the element to the incremental relayout.
fn rebuild_a_slide(first: &SlidBy<RectView>, second: &SlidBy<RectView>) -> (RebuildOutcome, bool) {
    let env = Environment::new();
    let fixture = kui::test_redraw::test_redraw_harness();
    let mut ctx = fixture.build_context(&env);
    let mut element = first.build_any(&mut ctx);
    let (outcome, matched) =
        Reconciler::reconcile_any_with_outcome(second, element.as_mut(), &mut ctx);
    assert!(matched, "a slide keeps its element type");
    (
        outcome,
        fixture.registry.is_layout_changed(element.element_id()),
    )
}

/// A slide's rebuild classifies its own change and passes its child's
/// through, as every wrapper does: a new source for its `x` is a content
/// change, a child whose content changed is one too, and nothing new is
/// none. A content change keeps the element tree's shape, so the frame
/// keeps its topology-keyed caches and re-lays only the slide's path.
#[test]
fn a_rebuild_of_a_slide_reports_its_own_change_and_its_child_outcome() {
    let x = Arc::new(AtomicI32::new(0));
    let slide = |x: &Arc<AtomicI32>, color| SlidBy {
        x: Arc::clone(x),
        child: RectView::filled(color).size(40.0, 40.0),
    };
    let a_new_source = Arc::new(AtomicI32::new(0));
    let mut failures = Vec::new();
    for (label, second, want) in [
        (
            "a new source for x",
            slide(&a_new_source, Color::RED),
            (RebuildOutcome::ContentChanged, true),
        ),
        (
            "a child whose color changed",
            slide(&x, Color::BLUE),
            (RebuildOutcome::ContentChanged, true),
        ),
        (
            "nothing new",
            slide(&x, Color::RED),
            (RebuildOutcome::NoChange, false),
        ),
    ] {
        let got = rebuild_a_slide(&slide(&x, Color::RED), &second);
        if got != want {
            failures.push(format!(
                "{label}: (outcome, layout id recorded) is {got:?}, expected {want:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A slide whose parent gives it a new source for its `x` is a frame of
/// the same tree: the frame repaints, keeps its structure and its layout
/// owner's cache, and the clean boundary below the slide replays its
/// capture under the move.
#[test]
fn a_slide_to_a_new_source_repaints_and_replays_the_boundary_below() {
    let offset = Observable::new(0_i32);
    let source = offset.clone();
    let mut harness = kui_test::Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                SlidBy {
                    x: Arc::new(AtomicI32::new(ctx.read(&source))),
                    child: red_and_blue_row().repaint_boundary(),
                }
            }))
        });
    harness.pump_until_idle();
    let (_, _, first) = harness.render_owned_recording();
    let [first] = first.as_slice() else {
        panic!("one boundary, one slice: {first:?}");
    };
    let capture = first.capture_id;
    let structural = harness.structural_version();
    let full = harness.full_relayout_passes();
    let content = harness.content_version();

    offset.set(12);
    harness.pump();
    let (_, _, moved) = harness.render_owned_recording();
    assert!(
        harness.content_version() > content,
        "the slide's frame must repaint"
    );
    assert_eq!(
        harness.structural_version(),
        structural,
        "a slide must not change the tree's structure"
    );
    assert_eq!(
        harness.full_relayout_passes(),
        full,
        "a slide must not discard the layout owner's cache"
    );
    assert!(
        matches!(
            moved.as_slice(),
            [slice] if slice.cache_hit
                && slice.capture_id == capture
                && slice.replay_delta == Some(Transform2D::translate(12.0, 0.0))
        ),
        "the boundary replays its capture under the slide: {moved:?}"
    );
}
