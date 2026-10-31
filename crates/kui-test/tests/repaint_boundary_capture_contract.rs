//! Which changes keep a repaint boundary's capture and which take a new one,
//! asserted on recorded capture ids and child render counts.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kui::component::data::If;
use kui::component::primitives::RectView;
use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, EventTimestamp, InputEvent, LayoutCtx, LayoutModifiers, RebuildOutcome, View,
    VisualModifiers,
};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use kui::reconciler::Reconciler;
use kui::render::{BoundaryCaptureId, Primitive, RenderContext};
use kui::state::Observable;
use kui::style::Color;
use kui::{CanvasView, HStack, Reactive, ReactiveContext};
use kui_test::{Harness, PrimitiveSnapshot};

#[derive(Default)]
struct Counts {
    renders: AtomicUsize,
    layouts: Mutex<Vec<(BoxConstraints, Size)>>,
    outcomes: Mutex<Vec<RebuildOutcome>>,
}
#[derive(Clone)]
struct Probe<V> {
    child: V,
    counts: Arc<Counts>,
    x: f32,
}
struct ProbeElement {
    id: ElementId,
    child: ElementNode,
    bounds: [Rect; 1],
    dirty: DirtyFlags,
    counts: Arc<Counts>,
    x: f32,
}
impl<V: View> View for Probe<V> {
    type Element = ProbeElement;
    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ProbeElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            bounds: [Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
            counts: self.counts.clone(),
            x: self.x,
        }
    }
    fn rebuild(&self, el: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(el, ctx).any_change()
    }
    fn rebuild_outcome(&self, el: &mut Self::Element, ctx: &mut BuildContext) -> RebuildOutcome {
        el.dirty.clear_rebuild();
        let (outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, el.child.as_mut(), ctx);
        assert!(matched);
        self.counts.outcomes.lock().unwrap().push(outcome);
        let moved = el.x != self.x;
        el.x = self.x;
        // A moved wrapper reports StructureChanged, so every tick is a full
        // relayout; the boundary below must keep its capture through it.
        if moved {
            RebuildOutcome::StructureChanged
        } else {
            outcome
        }
    }
}
impl Element for ProbeElement {
    fn layout(&mut self, c: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.child, c, true);
        self.bounds[0] = Rect::new(Point::ZERO, size);
        self.counts.layouts.lock().unwrap().push((c, size));
        size
    }
    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.counts.renders.fetch_add(1, Ordering::Relaxed);
        ctx.push_transform(Transform2D::translate(self.x, 0.0));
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
        &self.bounds
    }
    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }
    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}
fn id(h: &mut Harness) -> BoundaryCaptureId {
    let (_, _, slices) = h.render_owned_recording();
    assert_eq!(slices.len(), 1);
    slices[0].capture_id
}
fn canvas() -> CanvasView {
    CanvasView::new(|ctx, size| ctx.fill_rect(Rect::new(Point::ZERO, size), Color::RED))
}
#[derive(Clone, Copy, Debug)]
enum Cause {
    Equal,
    Structure,
    Colour,
    Translate,
}
fn keep<V: View + Clone + 'static>(body: impl Fn() -> V + Send + Sync + 'static, cause: Cause) {
    keep_in(body, cause, false);
}
fn keep_in<V: View + Clone + 'static>(
    body: impl Fn() -> V + Send + Sync + 'static,
    cause: Cause,
    stretch: bool,
) {
    let tick = Observable::new(0_u32);
    let state = tick.clone();
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            let state = state.clone();
            let observed = observed.clone();
            let body = Probe {
                child: body(),
                counts: observed,
                x: 0.0,
            }
            .repaint_boundary();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                let n = cx.read(&state);
                // Stable child descriptions are rebuilt by the scope each turn.
                let frame = kui::Frame::new(body.clone());
                let fixed = if stretch {
                    frame.fill_width().fill_height()
                } else {
                    frame
                };
                let sibling = If::new(
                    matches!(cause, Cause::Structure) && n > 0,
                    RectView::filled(Color::BLUE).size(10.0, 10.0),
                    RectView::filled(if matches!(cause, Cause::Colour) && n > 0 {
                        Color::GREEN
                    } else {
                        Color::BLUE
                    })
                    .size(10.0, 10.0),
                );
                Probe {
                    child: HStack::new((fixed, sibling)),
                    counts: Arc::new(Counts::default()),
                    x: if matches!(cause, Cause::Translate) {
                        n as f32
                    } else {
                        0.0
                    },
                }
            }))
        });
    h.pump_until_idle();
    let initial = id(&mut h);
    let renders = counts.renders.load(Ordering::Relaxed);
    for n in 1..=3 {
        tick.set(n);
        h.pump_until_idle();
        let next = id(&mut h);
        assert_eq!(next, initial, "{cause:?}");
        assert_eq!(counts.renders.load(Ordering::Relaxed), renders);
    }
}

macro_rules! keep_cases {
    ($equal:ident, $structure:ident, $colour:ident, $translate:ident, $body:expr) => {
        #[test]
        fn $equal() {
            keep($body, Cause::Equal);
        }
        #[test]
        fn $structure() {
            keep($body, Cause::Structure);
        }
        #[test]
        fn $colour() {
            keep($body, Cause::Colour);
        }
        #[test]
        fn $translate() {
            keep($body, Cause::Translate);
        }
    };
}
keep_cases!(
    fixed_rect_keeps_capture_across_equal_rerun,
    fixed_rect_keeps_capture_across_sibling_structure_change,
    fixed_rect_keeps_capture_across_sibling_colour_change,
    fixed_rect_keeps_capture_across_ancestor_translate,
    || RectView::filled(Color::RED).size(40.0, 40.0)
);
keep_cases!(
    framed_canvas_keeps_capture_across_equal_rerun,
    framed_canvas_keeps_capture_across_sibling_structure_change,
    framed_canvas_keeps_capture_across_sibling_colour_change,
    framed_canvas_keeps_capture_across_ancestor_translate,
    || canvas().frame_size(40.0, 40.0)
);
keep_cases!(
    rect_stack_keeps_capture_across_equal_rerun,
    rect_stack_keeps_capture_across_sibling_structure_change,
    rect_stack_keeps_capture_across_sibling_colour_change,
    rect_stack_keeps_capture_across_ancestor_translate,
    || HStack::new((
        RectView::filled(Color::RED).size(40.0, 40.0),
        RectView::filled(Color::GREEN).size(40.0, 40.0)
    ))
);
// Probe's boundary is below the stretch Frame, so both its loose measure
// and tight fill proposals reach the boundary on every full relayout.
#[test]
fn hugging_boundary_inside_stretching_frame_keeps_capture() {
    let tick = Observable::new(0_u32);
    let state = tick.clone();
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            let state = state.clone();
            let counts = observed.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| Probe {
                child: Probe {
                    child: RectView::filled(Color::RED).size(40.0, 40.0),
                    counts: counts.clone(),
                    x: 0.0,
                }
                .repaint_boundary()
                .fill_width()
                .fill_height(),
                counts: Arc::new(Counts::default()),
                x: cx.read(&state) as f32,
            }))
        });
    h.pump_until_idle();
    let initial = id(&mut h);
    let renders = counts.renders.load(Ordering::Relaxed);
    tick.set(1);
    h.pump_until_idle();
    assert_eq!(
        id(&mut h),
        initial,
        "layouts={:?}",
        counts.layouts.lock().unwrap()
    );
    assert_eq!(counts.renders.load(Ordering::Relaxed), renders);
}

// The boundary is all the scope describes, so the host renders it at the
// window size while it lays out at the size its content hugs. The two sizes
// differ on every frame: a relayout that returns the same layout size keeps
// the capture whatever size the capture was rendered at.
#[test]
fn hugging_root_boundary_keeps_capture_across_full_relayouts() {
    let tick = Observable::new(0_u32);
    let state = tick.clone();
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            let state = state.clone();
            let counts = observed.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| Probe {
                child: Probe {
                    child: RectView::filled(Color::RED).size(40.0, 40.0),
                    counts: counts.clone(),
                    x: 0.0,
                }
                .repaint_boundary(),
                counts: Arc::new(Counts::default()),
                x: cx.read(&state) as f32,
            }))
        });
    h.pump_until_idle();
    let (primitives, _, slices) = h.render_owned_recording();
    let Primitive::Rect(rect) = &primitives[0] else {
        panic!("rect")
    };
    assert_eq!(rect.world_bounds().size, Size::new(300.0, 100.0));
    let (_, laid_out) = *counts.layouts.lock().unwrap().last().unwrap();
    assert_eq!(laid_out, Size::new(40.0, 40.0));
    let initial = slices[0].capture_id;
    let renders = counts.renders.load(Ordering::Relaxed);
    for n in 1..=3 {
        let passes = h.full_relayout_passes();
        tick.set(n);
        h.pump_until_idle();
        assert!(
            h.full_relayout_passes() > passes,
            "tick {n} relays the tree"
        );
        assert_eq!(id(&mut h), initial, "tick {n}");
        assert_eq!(counts.renders.load(Ordering::Relaxed), renders);
    }
}

#[derive(Clone)]
struct RawEventView {
    layout_only: bool,
}
struct RawEventElement {
    id: ElementId,
    dirty: DirtyFlags,
    changed: bool,
    layout_only: bool,
}
impl View for RawEventView {
    type Element = RawEventElement;
    fn build(&self, _: &mut BuildContext) -> Self::Element {
        RawEventElement {
            id: ElementId::new(),
            dirty: DirtyFlags::default(),
            changed: false,
            layout_only: self.layout_only,
        }
    }
    fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
        false
    }
}
impl Element for RawEventElement {
    fn element_id(&self) -> ElementId {
        self.id
    }
    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }
    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
    fn layout(&mut self, c: BoxConstraints, _: &mut LayoutCtx) -> Size {
        c.constrain(Size::new(80.0, 60.0))
    }
    fn render(&self, ctx: &mut RenderContext, size: Size) {
        ctx.fill_rect(
            Rect::new(Point::ZERO, size),
            if self.changed {
                Color::GREEN
            } else {
                Color::RED
            },
        );
    }
    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }
    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
    fn participates_in_hit_testing(&self) -> bool {
        true
    }
}
impl EventHandler for RawEventElement {
    fn on_event(&mut self, event: &InputEvent, _: &EventContext, _: Rect) -> EventOutcome {
        if matches!(event, InputEvent::PointerEntered { .. }) {
            self.changed = true;
            if self.layout_only {
                EventOutcome::ignored().with_invalidation(kui::component::EventInvalidation::LAYOUT)
            } else {
                EventOutcome::redraw()
            }
        } else {
            EventOutcome::ignored()
        }
    }
}
fn raw_event_bust(layout_only: bool) {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(80.0, 60.0)
        .build(move || Box::new(RawEventView { layout_only }.repaint_boundary()));
    h.pump_until_idle();
    let before = id(&mut h);
    h.dispatch(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    let (primitives, _, slices) = h.render_owned_recording();
    assert_ne!(
        slices[0].capture_id, before,
        "raw event must recapture in the same frame"
    );
    assert!(primitives.iter().any(|p| matches!(p, Primitive::Rect(r) if r.fill.as_ref().and_then(|p| p.as_solid()) == Some(Color::GREEN))), "new green paint is present");
}
#[test]
fn raw_paint_event_busts_capture_in_same_frame() {
    raw_event_bust(false);
}
#[test]
fn raw_layout_event_busts_capture_in_same_frame() {
    raw_event_bust(true);
}

/// Takes the pointer while it lies over the boundary, and ignores it.
#[derive(Clone)]
struct Cover;
struct CoverElement(ElementId);
impl View for Cover {
    type Element = CoverElement;
    fn build(&self, _: &mut BuildContext) -> Self::Element {
        CoverElement(ElementId::new())
    }
    fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
        false
    }
}
impl Element for CoverElement {
    fn element_id(&self) -> ElementId {
        self.0
    }
    fn layout(&mut self, c: BoxConstraints, _: &mut LayoutCtx) -> Size {
        c.constrain(Size::new(80.0, 60.0))
    }
    fn render(&self, _: &mut RenderContext, _: Size) {}
    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }
    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
    fn participates_in_hit_testing(&self) -> bool {
        true
    }
}
impl EventHandler for CoverElement {}

// The pointer does not move: the element under it changes when the cover
// goes, and the hover refresh after that layout delivers `PointerEntered`.
// Nothing else in the frame touches the boundary, whose body, constraints
// and size are all unchanged.
#[test]
fn pointer_entered_after_layout_busts_capture_in_same_frame() {
    let covered = Observable::new(true);
    let state = covered.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(80.0, 60.0)
        .build(move || {
            let state = state.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                kui::ZStack::new((
                    RawEventView { layout_only: false }.repaint_boundary(),
                    If::new(cx.read(&state), Cover, kui::Empty),
                ))
            }))
        });
    h.pump_until_idle();
    h.dispatch(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    let (primitives, _, slices) = h.render_owned_recording();
    let before = slices[0].capture_id;
    assert!(
        primitives.iter().any(|p| matches!(p, Primitive::Rect(r) if r.fill.as_ref().and_then(|p| p.as_solid()) == Some(Color::RED))),
        "the cover kept the pointer from the element below"
    );

    covered.set(false);
    h.pump_until_idle();
    let (primitives, _, slices) = h.render_owned_recording();
    assert_ne!(slices[0].capture_id, before);
    assert!(primitives.iter().any(|p| matches!(p, Primitive::Rect(r) if r.fill.as_ref().and_then(|p| p.as_solid()) == Some(Color::GREEN))), "new green paint is present");
}

#[test]
fn root_fixed_rect_is_rendered_at_window_size() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(|| Box::new(RectView::filled(Color::RED).size(40.0, 40.0)));
    h.pump_until_idle();
    let rects = h.render();
    let Primitive::Rect(r) = &rects[0] else {
        panic!("rect")
    };
    assert_eq!(r.world_bounds().size, Size::new(300.0, 100.0));
}
#[test]
fn unframed_canvases_in_stack_emit_no_primitives() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(|| Box::new(HStack::new((canvas(), canvas()))));
    h.pump_until_idle();
    assert!(h.render().is_empty());
}

fn bust<V: View + 'static>(make: impl Fn(u32) -> V + Send + Sync + 'static) {
    let make = Arc::new(make);
    let tick = Observable::new(0_u32);
    let state = tick.clone();
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .deterministic_font()
        .build(move || {
            let state = state.clone();
            let make = make.clone();
            let counts = observed.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                Probe {
                    child: make(cx.read(&state)),
                    counts: counts.clone(),
                    x: 0.0,
                }
                .repaint_boundary()
            }))
        });
    h.pump_until_idle();
    let initial = id(&mut h);
    let renders = counts.renders.load(Ordering::Relaxed);
    tick.set(1);
    h.pump_until_idle();
    assert_ne!(id(&mut h), initial);
    assert!(counts.renders.load(Ordering::Relaxed) > renders);
}
#[test]
fn fill_change_busts() {
    bust(|n| RectView::filled(if n == 0 { Color::RED } else { Color::GREEN }));
}
#[test]
fn radius_change_busts() {
    bust(|n| RectView::filled(Color::RED).corner_radius(n as f32 * 10.0));
}
#[test]
fn fixed_size_change_busts() {
    bust(|n| RectView::filled(Color::RED).size(40.0 + n as f32 * 10.0, 40.0));
}
#[test]
fn spacing_change_busts() {
    bust(|n| {
        HStack::new((
            RectView::filled(Color::RED).size(20.0, 20.0),
            RectView::filled(Color::GREEN).size(20.0, 20.0),
        ))
        .spacing(n as f32 * 10.0)
    });
}
#[test]
fn if_branch_change_busts() {
    bust(|n| {
        If::new(
            n == 0,
            RectView::filled(Color::RED),
            RectView::filled(Color::GREEN),
        )
    });
}
#[test]
fn child_count_change_busts() {
    bust(|n| {
        HStack::new((
            RectView::filled(Color::RED).size(20.0, 20.0),
            If::new(
                n == 0,
                kui::Empty,
                RectView::filled(Color::GREEN).size(20.0, 20.0),
            ),
        ))
    });
}
#[test]
fn text_change_busts() {
    bust(|n| kui::TextView::new(if n == 0 { "first" } else { "second" }));
}
#[test]
fn new_canvas_closure_busts() {
    bust(|_| canvas());
}
#[test]
fn resize_changing_boundary_size_busts() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(|| Box::new(RectView::filled(Color::RED).repaint_boundary()));
    h.pump_until_idle();
    let before = id(&mut h);
    h.resize(400.0, 100.0);
    h.pump_until_idle();
    assert_ne!(id(&mut h), before);
}
#[test]
fn resize_outside_fixed_frame_keeps_boundary_constraints_and_capture() {
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            Box::new(
                Probe {
                    child: RectView::filled(Color::RED),
                    counts: observed.clone(),
                    x: 0.0,
                }
                .repaint_boundary()
                .frame_size(40.0, 40.0),
            )
        });
    h.pump_until_idle();
    let before = id(&mut h);
    let renders = counts.renders.load(Ordering::Relaxed);
    // Stay in the same size classes: crossing either 200 or 400 forces a
    // full-tree environment description, which correctly busts the capture.
    h.resize(350.0, 150.0);
    h.pump_until_idle();
    assert_eq!(id(&mut h), before);
    assert_eq!(counts.renders.load(Ordering::Relaxed), renders);
}
#[test]
fn paint_observable_inside_boundary_busts() {
    let value = Observable::new(0_u32);
    let state = value.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .deterministic_font()
        .build(move || {
            Box::new(
                kui::composites::reactive_text(state.clone(), |v: &u32| v.to_string())
                    .repaint_boundary(),
            )
        });
    h.pump_until_idle();
    let before = id(&mut h);
    value.set(7);
    h.pump_until_idle();
    assert_ne!(id(&mut h), before);
}

#[test]
fn font_scope_above_boundary_busts_text() {
    let value = Observable::new(12.0_f32);
    let state = value.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .deterministic_font()
        .build(move || {
            let state = state.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                kui::TextView::new("font metrics")
                    .repaint_boundary()
                    .font_size(cx.read(&state))
            }))
        });
    h.pump_until_idle();
    let before = id(&mut h);
    value.set(24.0);
    h.pump_until_idle();
    assert_ne!(id(&mut h), before);
}

#[derive(Clone)]
struct InsetReader;
struct InsetElement {
    id: ElementId,
    left: f32,
}
impl View for InsetReader {
    type Element = InsetElement;
    fn build(&self, _: &mut BuildContext) -> Self::Element {
        InsetElement {
            id: ElementId::new(),
            left: 0.0,
        }
    }
    fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
        false
    }
}
impl Element for InsetElement {
    fn element_id(&self) -> ElementId {
        self.id
    }
    fn layout(&mut self, c: BoxConstraints, cx: &mut LayoutCtx) -> Size {
        self.left = cx.safe_area_insets().left;
        c.constrain(Size::new(80.0, 60.0))
    }
    fn render(&self, cx: &mut RenderContext, _: Size) {
        cx.fill_rect(Rect::from_xywh(self.left, 0.0, 20.0, 20.0), Color::RED);
    }
}
#[test]
fn safe_area_change_under_unchanged_boundary_size_busts() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(80.0, 60.0)
        .build(|| Box::new(InsetReader.repaint_boundary().frame_size(80.0, 60.0)));
    h.pump_until_idle();
    let before = id(&mut h);
    h.container_mut()
        .set_root_safe_area_insets(kui::layout::EdgeInsets::new(0.0, 0.0, 0.0, 9.0));
    h.pump_until_idle();
    let (primitives, _, slices) = h.render_owned_recording();
    assert_ne!(slices[0].capture_id, before);
    let Primitive::Rect(rect) = &primitives[0] else {
        panic!("rect")
    };
    assert_eq!(rect.world_bounds().origin.x, 9.0);
}
#[test]
fn forced_environment_change_busts_render_time_read() {
    let body = CanvasView::new(|cx, size| {
        let colour = cx
            .environment()
            .get::<kui::environment::EnvFontSize>()
            .map_or(Color::RED, |_| Color::GREEN);
        cx.fill_rect(Rect::new(Point::ZERO, size), colour);
    });
    let mut h = Harness::builder()
        .legacy_pump()
        .size(80.0, 60.0)
        .build(move || Box::new(body.clone().repaint_boundary()));
    h.pump_until_idle();
    let before = id(&mut h);
    h.container_mut()
        .environment_mut()
        .insert(kui::environment::EnvFontSize(31.0));
    h.pump_until_idle();
    assert_ne!(id(&mut h), before);
}

#[test]
fn theme_change_busts_stable_canvas_reading_theme_at_render() {
    use kui::environment::{SystemColorScheme, ThemeController, ThemeMode, ThemeSelection};
    let theme = ThemeController::new(
        ThemeSelection::new(ThemeMode::Light, false),
        SystemColorScheme::Light,
        |selection, _| {
            if selection.palette {
                Color::GREEN
            } else {
                Color::RED
            }
        },
    );
    let body = CanvasView::new(|cx, size| {
        cx.fill_rect(Rect::new(Point::ZERO, size), *cx.theme::<Color>().unwrap())
    });
    let mut h = Harness::builder()
        .legacy_pump()
        .size(80.0, 60.0)
        .build(move || Box::new(body.clone().repaint_boundary()));
    h.container_mut().set_theme_controller(theme.erased());
    h.pump_until_idle();
    let before = id(&mut h);
    theme.set_palette(true);
    // The theme wakes the host via its redraw signal. Harness::pump gates
    // rebuild on tree/registry dirtiness, so enter the host rebuild phase
    // explicitly to synchronize the controller revision before settling.
    assert!(h.container_mut().rebuild());
    h.pump_until_idle();
    let (primitives, _, slices) = h.render_owned_recording();
    assert_ne!(slices[0].capture_id, before);
    assert!(primitives.iter().any(|p| matches!(p, Primitive::Rect(r) if r.fill.as_ref().and_then(|p| p.as_solid()) == Some(Color::GREEN))));
}

#[test]
fn animated_width_inside_boundary_busts_on_each_layout_tick() {
    use kui::animation::{AnimationSpec, with_animation};
    use kui::frame::Lane;
    use std::time::Duration;

    let width = Observable::new(40.0_f32);
    let state = width.clone();
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            let state = state.clone();
            let observed = observed.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                Probe {
                    child: RectView::filled(Color::RED).frame_width(cx.read(&state)),
                    counts: observed.clone(),
                    x: 0.0,
                }
                .repaint_boundary()
            }))
        });
    let recording = |h: &mut Harness| {
        let (primitives, _, slices) = h.render_owned_recording();
        assert_eq!(slices.len(), 1);
        assert_eq!(primitives.len(), 1);
        let Primitive::Rect(rect) = &primitives[0] else {
            panic!("animated rectangle")
        };
        (slices[0].capture_id, rect.world_bounds().size.width)
    };
    h.pump_until_idle();
    with_animation(AnimationSpec::linear(Duration::from_millis(200)), || {
        width.set(100.0)
    });
    // Rebuild attaches the lazy dimension controller. Advancing time alone
    // does not fire it: each tick also needs a pump to run the Layout lane.
    h.pump();
    // A controller created during rebuild joins the next scheduler fire.
    // Prime its first (zero-progress) sample at the same fixed clock time.
    h.pump();
    let before = recording(&mut h);
    let renders_before = counts.renders.load(Ordering::Relaxed);
    h.advance_time(Duration::from_millis(50));
    h.pump();
    assert!(h.last_fired_lanes().contains(Lane::Layout));
    let after = recording(&mut h);
    assert_ne!(after.0, before.0);
    assert!(after.1 > before.1 && after.1 < 100.0);
    assert!(counts.renders.load(Ordering::Relaxed) > renders_before);

    let renders_after = counts.renders.load(Ordering::Relaxed);
    h.advance_time(Duration::from_millis(50));
    h.pump();
    assert!(h.last_fired_lanes().contains(Lane::Layout));
    let next = recording(&mut h);
    assert_ne!(next.0, after.0);
    assert!(next.1 > after.1 && next.1 < 100.0);
    assert!(counts.renders.load(Ordering::Relaxed) > renders_after);
}

#[test]
fn nested_boundaries_both_drop_on_raw_event() {
    let mut h = Harness::builder().legacy_pump().size(80.0, 60.0).build(|| {
        Box::new(
            RawEventView { layout_only: false }
                .repaint_boundary()
                .repaint_boundary(),
        )
    });
    h.pump_until_idle();
    let before = id(&mut h);
    h.dispatch(InputEvent::MouseMoved {
        x: 20.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    let (primitives, _, slices) = h.render_owned_recording();
    assert_ne!(slices[0].capture_id, before);
    assert!(primitives.iter().any(|p| matches!(p, Primitive::Rect(r) if r.fill.as_ref().and_then(|p| p.as_solid()) == Some(Color::GREEN))));
}

#[test]
fn hugging_rect_in_stretching_frame_keeps_capture_across_equal_rerun() {
    keep_in(
        || RectView::filled(Color::RED).size(40.0, 40.0),
        Cause::Equal,
        true,
    );
}
#[test]
fn hugging_rect_in_stretching_frame_keeps_capture_across_sibling_structure_change() {
    keep_in(
        || RectView::filled(Color::RED).size(40.0, 40.0),
        Cause::Structure,
        true,
    );
}
#[test]
fn hugging_rect_in_stretching_frame_keeps_capture_across_sibling_colour_change() {
    keep_in(
        || RectView::filled(Color::RED).size(40.0, 40.0),
        Cause::Colour,
        true,
    );
}
#[test]
fn hugging_rect_in_stretching_frame_keeps_capture_across_ancestor_translate() {
    keep_in(
        || RectView::filled(Color::RED).size(40.0, 40.0),
        Cause::Translate,
        true,
    );
}

#[derive(Clone)]
struct TextEnvelope;
struct TextEnvelopeElement {
    id: ElementId,
    child: ElementNode,
    bounds: [Rect; 1],
}
impl View for TextEnvelope {
    type Element = TextEnvelopeElement;
    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        TextEnvelopeElement {
            id: ElementId::new(),
            child: kui::TextView::new("one two three four five six seven eight nine ten")
                .build_any(ctx),
            bounds: [Rect::ZERO],
        }
    }
    fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
        false
    }
}
impl Element for TextEnvelopeElement {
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
        &self.bounds
    }
    fn layout(&mut self, c: BoxConstraints, cx: &mut LayoutCtx) -> Size {
        let size = cx.layout_child(
            &mut self.child,
            BoxConstraints::loose(Size::new(c.max.width, 100.0)),
            true,
        );
        self.bounds[0] = Rect::new(Point::ZERO, size);
        c.constrain(Size::new(40.0, 100.0))
    }
    fn render(&self, cx: &mut RenderContext, _: Size) {
        self.child.render(cx, self.bounds[0].size);
    }
}
#[test]
fn resize_constraints_rewrap_text_inside_same_sized_boundary() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(390.0, 100.0)
        .deterministic_font()
        .build(|| Box::new(kui::VStack::new((TextEnvelope.repaint_boundary(),))));
    h.pump_until_idle();
    let before = id(&mut h);
    let old = h.render();
    h.resize(200.0, 100.0);
    h.pump_until_idle();
    assert_ne!(id(&mut h), before);
    let new = h.render();
    assert_ne!(new, old, "the recorded text layout really rewrapped");
    let new = PrimitiveSnapshot::new(new);
    let old = PrimitiveSnapshot::new(old);
    let new_text = new.text_primitives();
    let old_text = old.text_primitives();
    assert_eq!(new_text.len(), 1);
    assert_eq!(old_text.len(), 1);
    assert!(
        new_text[0].bounds_height > old_text[0].bounds_height,
        "narrower constraints add a line while the enclosing boundary stays 40x100"
    );
}
// A flexible stack measures, grows and cross-fills its child, and the
// stretching frame asks loose then tight: several proposals reach the
// boundary on each of the wrapper's full relayouts.
#[test]
fn hugging_boundary_in_flexible_stack_keeps_capture_across_ten_relayouts() {
    let tick = Observable::new(0_u32);
    let state = tick.clone();
    let counts = Arc::new(Counts::default());
    let observed = counts.clone();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(300.0, 100.0)
        .build(move || {
            let state = state.clone();
            let counts = observed.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| Probe {
                x: cx.read(&state) as f32,
                counts: Arc::new(Counts::default()),
                child: HStack::new((
                    Probe {
                        child: RectView::filled(Color::RED).size(40.0, 40.0),
                        counts: counts.clone(),
                        x: 0.0,
                    }
                    .repaint_boundary()
                    .fill_width()
                    .fill_height()
                    .flexible(),
                    RectView::filled(Color::BLUE).size(40.0, 40.0),
                )),
            }))
        });
    h.pump_until_idle();
    let first = id(&mut h);
    let renders = counts.renders.load(Ordering::Relaxed);
    for n in 1..=10 {
        tick.set(n);
        h.pump_until_idle();
        assert_eq!(id(&mut h), first, "relayout {n}");
        assert_eq!(counts.renders.load(Ordering::Relaxed), renders);
    }
}
