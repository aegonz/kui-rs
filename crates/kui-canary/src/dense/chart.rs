//! `DenseChart`: B1-B4's chart, with client-app's per-paint costs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use kui::DirtyRegistry;
use kui::component::{
    BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventInvalidation, EventOutcome,
    InputEvent, LayoutCtx, Lifecycle, PointerGestureEvent, View,
};
use kui::frame::{Activity, ControlFlow, Lane};
use kui::input::{CursorStyle, MouseButton};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::render::{Primitive, RenderContext};
use kui::scheduler::FrameRegistration;
use parking_lot::Mutex;

use super::ChartData;
use super::paint::{self, Panes};
use crate::chart::model::ChartModelReplica;
use crate::chart::paint::paint_crosshair;
use crate::chart::section::{SectionCache, fingerprint};
use crate::workload::{WorkloadCounters, bump};

/// Fewest visible bars (B1's tightest zoom).
pub const MIN_VISIBLE: usize = 80;
/// Most visible bars (B1's widest zoom).
pub const MAX_VISIBLE: usize = 2_000;
const MIN_PRICE_SCALE_MILLI: u64 = 100;
const MAX_PRICE_SCALE_MILLI: u64 = 10_000;
/// Points of axis drag that scale the price range by e.
pub const AXIS_DRAG_POINTS: f32 = 100.0;

/// Zoom, pan and price scale, shared by the charts that link them.
#[derive(Debug)]
pub struct ChartView {
    visible: AtomicUsize,
    pan_bars: AtomicUsize,
    price_scale_milli: AtomicU64,
}

impl ChartView {
    /// A view of `visible` bars at the newest bar, scale 1.
    pub fn new(visible: usize) -> Arc<Self> {
        Arc::new(Self {
            visible: AtomicUsize::new(visible.clamp(MIN_VISIBLE, MAX_VISIBLE)),
            pan_bars: AtomicUsize::new(0),
            price_scale_milli: AtomicU64::new(1_000),
        })
    }

    /// Visible bars.
    pub fn visible(&self) -> usize {
        self.visible.load(Ordering::Acquire)
    }

    /// Show `bars` bars, within 80 and 2,000.
    pub fn set_visible(&self, bars: usize) {
        self.visible
            .store(bars.clamp(MIN_VISIBLE, MAX_VISIBLE), Ordering::Release);
    }

    /// Bars between the newest bar and the window's end.
    pub fn pan_bars(&self) -> usize {
        self.pan_bars.load(Ordering::Acquire)
    }

    /// Pan to `bars` back from the newest.
    pub fn set_pan_bars(&self, bars: usize) {
        self.pan_bars.store(bars, Ordering::Release);
    }

    /// Pan `bars` toward older bars (positive) or newer (negative); the
    /// newest bar stops it, and the render clamps the oldest.
    pub fn pan_by(&self, bars: i64) {
        let step = bars.unsigned_abs() as usize;
        let _ = self
            .pan_bars
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |pan| {
                Some(if bars >= 0 {
                    pan.saturating_add(step)
                } else {
                    pan.saturating_sub(step)
                })
            });
    }

    /// The price range's scale about its middle.
    pub fn price_scale(&self) -> f64 {
        self.price_scale_milli.load(Ordering::Acquire) as f64 / 1_000.0
    }

    /// Multiply the price range by `factor`, within 0.1x and 10x.
    pub fn scale_price(&self, factor: f64) {
        let _ = self
            .price_scale_milli
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |milli| {
                let next = (milli as f64 * factor).round().max(0.0) as u64;
                Some(next.clamp(MIN_PRICE_SCALE_MILLI, MAX_PRICE_SCALE_MILLI))
            });
    }

    /// Set the price range's scale, within 0.1x and 10x.
    pub fn set_price_scale(&self, scale: f64) {
        let milli = (scale * 1_000.0).round().max(0.0) as u64;
        self.price_scale_milli.store(
            milli.clamp(MIN_PRICE_SCALE_MILLI, MAX_PRICE_SCALE_MILLI),
            Ordering::Release,
        );
    }

    /// Back to the newest bar at scale 1.
    pub fn reset(&self) {
        self.pan_bars.store(0, Ordering::Release);
        self.price_scale_milli.store(1_000, Ordering::Release);
    }
}

/// The bars `start..end` a chart shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// First shown bar.
    pub start: usize,
    /// One past the last shown bar.
    pub end: usize,
    /// The view is panned and its first bar is the oldest resident bar.
    pub at_oldest: bool,
}

/// `visible` bars ending `pan_bars` back from the newest of `len`, within
/// the newest `resident`.
pub fn window(len: usize, resident: usize, visible: usize, pan_bars: usize) -> Window {
    let oldest = len.saturating_sub(resident);
    let span = visible.min(len - oldest);
    let end = len.saturating_sub(pan_bars).max(oldest + span);
    let start = end - span;
    Window {
        start,
        end,
        at_oldest: pan_bars > 0 && start == oldest,
    }
}

/// B1-B4's chart.
#[derive(Clone)]
pub struct DenseChart {
    data: Arc<dyn ChartData>,
    view: Arc<ChartView>,
    counters: Arc<WorkloadCounters>,
    rendered: Arc<AtomicU64>,
    compare: bool,
    grid_lines: usize,
}

impl DenseChart {
    /// A chart over `data`, following `view`, counting into `counters`.
    pub fn new(
        data: Arc<dyn ChartData>,
        view: Arc<ChartView>,
        counters: Arc<WorkloadCounters>,
        grid_lines: usize,
    ) -> Self {
        Self {
            data,
            view,
            counters,
            rendered: Arc::new(AtomicU64::new(0)),
            compare: false,
            grid_lines,
        }
    }

    /// The chart in compare mode, with two overlay symbols.
    #[must_use]
    pub fn compare(mut self) -> Self {
        self.compare = true;
        self
    }

    /// The publication this chart last rendered (B3 and B4's group check).
    pub fn rendered_mark(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.rendered)
    }
}

impl View for DenseChart {
    type Element = DenseChartElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        DenseChartElement {
            id: ElementId::new(),
            data: Arc::clone(&self.data),
            view: Arc::clone(&self.view),
            counters: Arc::clone(&self.counters),
            rendered: Arc::clone(&self.rendered),
            compare: self.compare,
            grid_lines: self.grid_lines,
            sections: Mutex::new(DenseSections::default()),
            at_oldest: AtomicBool::new(false),
            slot_width: AtomicU32::new(1.0_f32.to_bits()),
            registry: None,
            crosshair: None,
            gesture: None,
            axis_drag: None,
            forming_wake: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        let new_data = !Arc::ptr_eq(&element.data, &self.data);
        if new_data {
            element.data.detach(element.id);
            element.data = Arc::clone(&self.data);
            if let Some(registry) = &element.registry {
                element.data.attach(Arc::clone(registry), element.id);
            }
            // The new source has not been asked for a backfill yet.
            element.at_oldest.store(false, Ordering::Release);
        }
        // The element paints what its latest chart describes: the view it
        // follows, the counters and mark it writes, its grid and compare mode.
        let changed = new_data
            || !Arc::ptr_eq(&element.view, &self.view)
            || !Arc::ptr_eq(&element.counters, &self.counters)
            || !Arc::ptr_eq(&element.rendered, &self.rendered)
            || element.compare != self.compare
            || element.grid_lines != self.grid_lines;
        if changed {
            element.view = Arc::clone(&self.view);
            element.counters = Arc::clone(&self.counters);
            element.rendered = Arc::clone(&self.rendered);
            element.compare = self.compare;
            element.grid_lines = self.grid_lines;
            element.dirty.mark_paint();
        }
        changed
    }
}

#[derive(Default)]
struct DenseSections {
    background: SectionCache,
    time_grid: SectionCache,
    drawings: SectionCache,
}

/// A pan or pinch in progress.
#[derive(Clone, Copy, Debug)]
struct Gesture {
    /// Visible bars when it started.
    base_visible: f64,
    /// Product of `1 + scale_delta` so far.
    scale: f64,
    /// Bars of pan not yet applied.
    pan_residual: f32,
}

/// A price-axis drag in progress.
#[derive(Clone, Copy, Debug)]
struct AxisDrag {
    start_y: f32,
    start_scale: f64,
}

/// Element of [`DenseChart`].
pub struct DenseChartElement {
    id: ElementId,
    data: Arc<dyn ChartData>,
    view: Arc<ChartView>,
    counters: Arc<WorkloadCounters>,
    rendered: Arc<AtomicU64>,
    compare: bool,
    grid_lines: usize,
    sections: Mutex<DenseSections>,
    at_oldest: AtomicBool,
    /// The last paint's bar slot width, which converts a pan's points to bars.
    slot_width: AtomicU32,
    registry: Option<Arc<DirtyRegistry>>,
    crosshair: Option<Point>,
    gesture: Option<Gesture>,
    axis_drag: Option<AxisDrag>,
    forming_wake: Option<FrameRegistration>,
    dirty: DirtyFlags,
}

impl DenseChartElement {
    /// The view this chart follows.
    pub const fn view(&self) -> &Arc<ChartView> {
        &self.view
    }

    fn count_clones(&self, model: &ChartModelReplica, clones: u64) -> u64 {
        let bytes = model.heap_bytes() as u64 * clones;
        bump(&self.counters.model_clones, clones);
        bump(&self.counters.clone_bytes, bytes);
        bytes
    }

    /// client-app clones the model at least twice per pointer event
    /// (`workloads.md` §5).
    fn input_clones(&self) {
        let (sampled, _) = self.data.sample();
        let copy = std::hint::black_box(sampled.clone());
        let bytes = self.count_clones(&copy, 2);
        bump(&self.counters.input_events, 1);
        bump(&self.counters.input_clone_bytes, bytes);
    }

    /// Ask the source for one backfill each time the view reaches the
    /// oldest resident bar.
    fn note_window(&self, at_oldest: bool) {
        if !at_oldest {
            self.at_oldest.store(false, Ordering::Release);
        } else if !self.at_oldest.swap(true, Ordering::AcqRel) {
            self.data.request_backfill();
        }
    }

    fn gesture_start(&self) -> Gesture {
        Gesture {
            base_visible: self.view.visible() as f64,
            scale: 1.0,
            pan_residual: 0.0,
        }
    }

    /// Pan by `points`, in whole bars of the last paint's width, within the
    /// newest bar and the oldest resident bar.
    fn pan(&mut self, points: f32) {
        let slot = f32::from_bits(self.slot_width.load(Ordering::Acquire)).max(1e-3);
        let start = self.gesture_start();
        let gesture = self.gesture.get_or_insert(start);
        gesture.pan_residual += points / slot;
        let whole = gesture.pan_residual.trunc();
        gesture.pan_residual -= whole;
        self.view.pan_by(whole as i64);
        let oldest = self.data.resident().saturating_sub(self.view.visible());
        if self.view.pan_bars() > oldest {
            self.view.set_pan_bars(oldest);
        }
    }

    fn pinch(&mut self, scale_delta: f32) {
        let start = self.gesture_start();
        let gesture = self.gesture.get_or_insert(start);
        gesture.scale *= 1.0 + f64::from(scale_delta);
        let visible = (gesture.base_visible / gesture.scale.max(1e-6)).round();
        self.view.set_visible(visible as usize);
    }

    fn on_axis(bounds: Rect, x: f32) -> bool {
        x - bounds.origin.x > paint::plot_area(bounds.size).right()
    }

    /// Paint `model`; the text runs it emitted.
    fn paint_model(&self, ctx: &mut RenderContext, size: Size, model: &ChartModelReplica) -> u64 {
        let shown = window(
            model.candles.len(),
            self.data.resident(),
            self.view.visible(),
            self.view.pan_bars(),
        );
        self.note_window(shown.at_oldest);
        let visible = &model.candles[shown.start..shown.end];
        if visible.is_empty() {
            return 0;
        }
        let panes = Panes::new(size, visible, self.view.price_scale());
        self.slot_width
            .store(panes.price.slot_width().to_bits(), Ordering::Release);
        let lines = self.grid_lines;
        let [width, height] = panes.price.size_key();
        let bars = visible.len() as u64;
        {
            let mut sections = self.sections.lock();
            sections
                .background
                .render(ctx, fingerprint(&[width, height]), |ctx| {
                    paint::paint_background(ctx, &panes);
                });
            let first = visible[0].time_s as u64;
            sections.time_grid.render(
                ctx,
                fingerprint(&[width, height, first, bars, lines as u64]),
                |ctx| paint::paint_time_grid(ctx, &panes, visible.len(), lines),
            );
            let scale = self.view.price_scale().to_bits();
            sections.drawings.render(
                ctx,
                fingerprint(&[width, height, shown.start as u64, bars, scale]),
                |ctx| paint::paint_drawings(ctx, &panes),
            );
        }
        paint::paint_price_grid(ctx, &panes, lines);
        paint::paint_bars(ctx, &panes, visible);
        paint::paint_outputs(ctx, &panes, model, shown.start, visible);
        if self.compare {
            paint::paint_compare(ctx, &panes, model, shown.start, visible);
        }
        // Only the axes and the crosshair emit text, and they paint last, so
        // the text runs are counted over their few primitives rather than
        // over the whole paint, which is about 24k primitives at V = 2,000.
        let labels = ctx.primitive_count();
        paint::paint_axes(ctx, &panes, visible, lines, model.last_price);
        if let Some(at) = self.crosshair {
            paint_crosshair(ctx, &panes.price, at, model);
        }
        let texts = ctx
            .primitives()
            .get(labels..)
            .unwrap_or_default()
            .iter()
            .filter(|primitive| matches!(primitive, Primitive::Text(_)))
            .count();
        texts as u64
    }
}

impl Element for DenseChartElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let desired = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                0.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                0.0
            },
        );
        constraints.constrain(desired)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        // Every emitter adds at most one primitive (an open clip culls the
        // rest) and a section replays what it recorded, so the count's growth
        // across this render is what this chart submitted.
        let from = ctx.primitive_count();
        // client-app clones its ChartModel twice per chart per paint
        // (`workloads.md` §5).
        let (sampled, publication) = self.data.sample();
        let model = sampled.clone();
        self.count_clones(&model, 2);
        let texts = self.paint_model(ctx, size, &model);
        self.rendered.store(publication, Ordering::Release);
        let emitted = ctx.primitive_count().saturating_sub(from);
        bump(&self.counters.chart_primitives, emitted as u64);
        bump(&self.counters.text_runs, texts);
    }

    fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
        let plot = paint::plot_area(bounds.size);
        if local_pos.x > plot.right() {
            Some(CursorStyle::ResizeNorthSouth)
        } else if paint::near_drawing(paint::price_pane(bounds.size), local_pos) {
            Some(CursorStyle::Grab)
        } else if plot.contains(local_pos) {
            Some(CursorStyle::Crosshair)
        } else {
            None
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    /// The pan and pinch channel hit-tests pointer-signal targets only.
    fn participates_in_pointer_signals(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl EventHandler for DenseChartElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x,
                y,
                ..
            } if Self::on_axis(bounds, *x) => {
                self.axis_drag = Some(AxisDrag {
                    start_y: *y,
                    start_scale: self.view.price_scale(),
                });
                self.crosshair = None;
                self.input_clones();
                EventOutcome::capture_current(ctx).with_invalidation(EventInvalidation::PAINT)
            }
            // kui ends a capture on any button's release, so the drag ends
            // with it rather than waiting for the left button.
            InputEvent::MouseButton { pressed: false, .. } if self.axis_drag.is_some() => {
                self.axis_drag = None;
                self.input_clones();
                EventOutcome::release().with_invalidation(EventInvalidation::PAINT)
            }
            // The host also ends a capture without a release (a window blur),
            // and a drag that outlived it would scale the range on hover.
            InputEvent::PointerCaptureLost { .. } => {
                self.axis_drag = None;
                EventOutcome::handled()
            }
            InputEvent::MouseMoved { x, y, .. } => {
                if let Some(drag) = self.axis_drag {
                    let factor = f64::from((*y - drag.start_y) / AXIS_DRAG_POINTS).exp();
                    self.view.set_price_scale(drag.start_scale * factor);
                } else {
                    self.crosshair = Some(Point::new(x - bounds.origin.x, y - bounds.origin.y));
                }
                self.input_clones();
                EventOutcome::redraw()
            }
            InputEvent::MouseLeft { .. } => {
                self.crosshair = None;
                EventOutcome::redraw()
            }
            _ => EventOutcome::ignored(),
        }
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        match event {
            PointerGestureEvent::PanZoomStart { .. } => self.gesture = Some(self.gesture_start()),
            PointerGestureEvent::PanZoomUpdate {
                pan_delta,
                scale_delta,
                ..
            } => {
                if *scale_delta != 0.0 {
                    self.pinch(*scale_delta);
                }
                if pan_delta.0 != 0.0 {
                    self.pan(pan_delta.0);
                }
            }
            PointerGestureEvent::PanZoomEnd { .. } | PointerGestureEvent::PanZoomCancel { .. } => {
                self.gesture = None;
            }
            // The vocabulary grows by addition: a gesture this chart does
            // not know changes nothing.
            _ => return EventOutcome::ignored(),
        }
        self.input_clones();
        EventOutcome::redraw()
    }
}

impl Lifecycle for DenseChartElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let Some(registry) = ctx.dirty_registry().map(Arc::clone) else {
            return;
        };
        self.data.attach(Arc::clone(&registry), self.id);
        self.registry = Some(registry);
        // Forming animations stay on (`workloads.md` §5): an endless Paint
        // registration repaints the chart every frame.
        self.forming_wake = Some(
            ctx.on_frame(Lane::Paint, Activity::Essential, |_| ControlFlow::Continue)
                .endless(),
        );
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.forming_wake = None;
        self.data.detach(self.id);
        self.registry = None;
    }
}

#[cfg(test)]
mod tests {
    use kui::DirtyRegistry;
    use kui::component::{EventTimestamp, PointerGestureEvent};
    use kui::environment::Environment;
    use kui::input::{CursorStyle, Modifiers};
    use kui_test::Harness;

    use super::*;
    use crate::dense::RESIDENT_BARS;
    use crate::dense::feed::DenseFeed;
    use crate::dense::paint::OUTPUTS_PER_BAR;
    use crate::probe::{gesture, move_pointer, press_at};
    use crate::weights::ReplicaWeights;
    use crate::workload::read;

    fn chart() -> (DenseChart, Arc<DenseFeed>, Arc<WorkloadCounters>) {
        let counters = Arc::new(WorkloadCounters::default());
        let feed = DenseFeed::new(&ReplicaWeights::default(), Arc::clone(&counters));
        let data: Arc<dyn ChartData> = Arc::clone(&feed) as Arc<dyn ChartData>;
        let chart = DenseChart::new(data, ChartView::new(500), Arc::clone(&counters), 12);
        (chart, feed, counters)
    }

    fn harness(chart: DenseChart) -> Harness {
        let mut harness = Harness::builder()
            .size(600.0, 450.0)
            .build(move || Box::new(chart.clone()));
        harness.pump_until_idle();
        harness
    }

    #[test]
    fn the_view_clamps_zoom_and_price_scale() {
        let view = ChartView::new(10);
        assert_eq!(view.visible(), MIN_VISIBLE);
        view.set_visible(9_999);
        assert_eq!(view.visible(), MAX_VISIBLE);
        view.scale_price(1_000.0);
        assert!((view.price_scale() - 10.0).abs() < 1e-9);
        view.pan_by(-5);
        assert_eq!(view.pan_bars(), 0);
        view.pan_by(30);
        assert_eq!(view.pan_bars(), 30);
        view.reset();
        assert_eq!(view.pan_bars(), 0);
        assert!((view.price_scale() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_window_stops_at_the_oldest_resident_bar() {
        assert_eq!(
            window(20_150, 4_000, 500, 0),
            Window {
                start: 19_650,
                end: 20_150,
                at_oldest: false
            }
        );
        assert_eq!(
            window(20_150, 4_000, 500, 9_999),
            Window {
                start: 16_150,
                end: 16_650,
                at_oldest: true
            }
        );
    }

    #[test]
    fn every_paint_clones_the_model_twice() {
        let (chart, feed, counters) = chart();
        let mut harness = harness(chart);
        let clones = read(&counters.model_clones);
        let primitives = read(&counters.chart_primitives);
        let texts = read(&counters.text_runs);
        feed.publish_print();
        harness.pump();
        assert_eq!(read(&counters.model_clones) - clones, 2);
        let emitted = read(&counters.chart_primitives) - primitives;
        assert!(
            emitted >= (OUTPUTS_PER_BAR * 500 - 8) as u64,
            "series alone are 12V - 8: {emitted}"
        );
        assert_eq!(
            read(&counters.text_runs) - texts,
            2 * 12 + 2,
            "the axes' labels"
        );
    }

    #[test]
    fn a_crosshair_paint_counts_its_labels_too() {
        let (chart, _feed, counters) = chart();
        let mut harness = harness(chart);
        move_pointer(&mut harness, 300.0, 200.0);
        let texts = read(&counters.text_runs);
        harness.pump();
        assert_eq!(
            read(&counters.text_runs) - texts,
            2 * 12 + 2 + 2,
            "the axes' labels, the crosshair's price tag and its readout"
        );
    }

    #[test]
    fn the_counted_text_runs_are_every_text_run_of_the_paint() {
        let (chart, _feed, counters) = chart();
        let env = Environment::new();
        let mut element = chart.build(&mut BuildContext::new(&env));
        element.crosshair = Some(Point::new(120.0, 90.0));
        let mut ctx = RenderContext::new();
        element.render(&mut ctx, Size::new(600.0, 450.0));
        let scanned = ctx
            .primitives()
            .iter()
            .filter(|primitive| matches!(primitive, Primitive::Text(_)))
            .count();
        assert_eq!(read(&counters.text_runs), scanned as u64);
        assert_eq!(
            read(&counters.chart_primitives),
            ctx.primitive_count() as u64
        );
    }

    #[test]
    fn the_forming_wake_asks_for_a_paint_every_frame() {
        let (chart, _feed, _counters) = chart();
        let mut harness = harness(chart);
        assert_eq!(harness.registration_stats().endless, 1);
        for _ in 0..3 {
            harness.pump();
            assert!(harness.last_fired_lanes().contains(Lane::Paint));
        }
    }

    #[test]
    fn a_pointer_move_clones_twice_and_counts_as_input() {
        let (chart, _feed, counters) = chart();
        let mut harness = harness(chart);
        let clones = read(&counters.model_clones);
        move_pointer(&mut harness, 300.0, 200.0);
        assert_eq!(read(&counters.input_events), 1);
        assert_eq!(read(&counters.model_clones) - clones, 2);
        assert!(
            read(&counters.input_clone_bytes) > 2_000_000,
            "two ChartModel-sized clones"
        );
    }

    struct Fixed {
        model: ChartModelReplica,
        backfills: AtomicU64,
    }

    impl ChartData for Fixed {
        fn sample(&self) -> (ChartModelReplica, u64) {
            (self.model.clone(), 0)
        }

        fn attach(&self, _registry: Arc<DirtyRegistry>, _id: ElementId) {}

        fn detach(&self, _id: ElementId) {}

        fn request_backfill(&self) {
            self.backfills.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[test]
    fn the_oldest_resident_bar_requests_one_backfill() {
        let data = Arc::new(Fixed {
            model: ChartModelReplica::synthetic(&ReplicaWeights::default()),
            backfills: AtomicU64::new(0),
        });
        let view = ChartView::new(500);
        view.set_pan_bars(10_000);
        let chart = DenseChart::new(
            Arc::clone(&data) as Arc<dyn ChartData>,
            Arc::clone(&view),
            Arc::new(WorkloadCounters::default()),
            12,
        );
        let mut harness = harness(chart);
        harness.pump();
        harness.pump();
        assert_eq!(
            data.backfills.load(Ordering::Acquire),
            1,
            "once until the view leaves the oldest bar"
        );
        view.set_pan_bars(0);
        harness.pump();
        view.set_pan_bars(10_000);
        harness.pump();
        assert_eq!(data.backfills.load(Ordering::Acquire), 2);
    }

    #[test]
    fn a_rebuild_takes_every_field_of_the_new_chart() {
        let (chart, feed, counters) = chart();
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);
        let mut element = chart.build(&mut ctx);
        let size = Size::new(600.0, 450.0);
        element.render(&mut RenderContext::new(), size);
        let plain = read(&counters.chart_primitives);
        let view = ChartView::new(500);
        let fresh = Arc::new(WorkloadCounters::default());
        let next = DenseChart::new(
            Arc::clone(&chart.data),
            Arc::clone(&view),
            Arc::clone(&fresh),
            6,
        )
        .compare();
        assert!(
            next.rebuild(&mut element, &mut ctx),
            "a new view, counters, mark, grid and compare mode"
        );
        assert!(Arc::ptr_eq(element.view(), &view));
        feed.publish_print();
        element.render(&mut RenderContext::new(), size);
        assert_eq!(
            read(&counters.model_clones),
            2,
            "the old counters saw the first paint only"
        );
        assert_eq!(read(&fresh.model_clones), 2);
        assert_eq!(read(&fresh.text_runs), 2 * 6 + 2, "six grid lines");
        assert_eq!(
            read(&fresh.chart_primitives),
            plain - 4 * 6 + 2 * 499,
            "two compare lines of 499 segments; six grid lines fewer, four primitives each"
        );
        assert_eq!(next.rendered_mark().load(Ordering::Acquire), 1);
        assert!(
            !next.clone().rebuild(&mut element, &mut ctx),
            "the same chart again changes nothing"
        );
    }

    #[test]
    fn a_rebuild_that_changes_any_one_field_is_a_change() {
        let (chart, _feed, _counters) = chart();
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);
        let variants = [
            DenseChart {
                view: ChartView::new(500),
                ..chart.clone()
            },
            DenseChart {
                counters: Arc::new(WorkloadCounters::default()),
                ..chart.clone()
            },
            DenseChart {
                rendered: Arc::new(AtomicU64::new(0)),
                ..chart.clone()
            },
            DenseChart {
                grid_lines: 6,
                ..chart.clone()
            },
            chart.clone().compare(),
        ];
        for (index, variant) in variants.iter().enumerate() {
            let mut element = chart.build(&mut ctx);
            assert!(variant.rebuild(&mut element, &mut ctx), "variant {index}");
            assert!(
                !variant.rebuild(&mut element, &mut ctx),
                "variant {index} again"
            );
        }
    }

    #[test]
    fn a_rebuild_onto_a_new_source_asks_it_for_its_own_backfill() {
        let fixed = || {
            Arc::new(Fixed {
                model: ChartModelReplica::synthetic(&ReplicaWeights::default()),
                backfills: AtomicU64::new(0),
            })
        };
        let (first, second) = (fixed(), fixed());
        let view = ChartView::new(500);
        view.set_pan_bars(10_000);
        let counters = Arc::new(WorkloadCounters::default());
        let chart = |data: &Arc<Fixed>| {
            DenseChart::new(
                Arc::clone(data) as Arc<dyn ChartData>,
                Arc::clone(&view),
                Arc::clone(&counters),
                12,
            )
        };
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);
        let mut element = chart(&first).build(&mut ctx);
        let size = Size::new(600.0, 450.0);
        element.render(&mut RenderContext::new(), size);
        assert!(chart(&second).rebuild(&mut element, &mut ctx));
        element.render(&mut RenderContext::new(), size);
        assert_eq!(first.backfills.load(Ordering::Acquire), 1);
        assert_eq!(
            second.backfills.load(Ordering::Acquire),
            1,
            "the new source was never asked"
        );
    }

    fn linked(view: &Arc<ChartView>) -> (DenseChart, Arc<WorkloadCounters>) {
        let counters = Arc::new(WorkloadCounters::default());
        let feed = DenseFeed::new(&ReplicaWeights::default(), Arc::clone(&counters));
        let chart = DenseChart::new(
            feed as Arc<dyn ChartData>,
            Arc::clone(view),
            Arc::clone(&counters),
            12,
        );
        (chart, counters)
    }

    fn update(harness: &mut Harness, pan: f32, scale: f32) {
        gesture(
            harness,
            PointerGestureEvent::PanZoomUpdate {
                pan_delta: (pan, 0.0),
                scale_delta: scale,
                x: 300.0,
                y: 200.0,
                timestamp: EventTimestamp::now(),
            },
        );
    }

    fn start(harness: &mut Harness) {
        gesture(
            harness,
            PointerGestureEvent::PanZoomStart {
                x: 300.0,
                y: 200.0,
                timestamp: EventTimestamp::now(),
            },
        );
    }

    fn end(harness: &mut Harness) {
        gesture(
            harness,
            PointerGestureEvent::PanZoomEnd {
                x: 300.0,
                y: 200.0,
                timestamp: EventTimestamp::now(),
            },
        );
    }

    #[test]
    fn a_pan_moves_the_linked_view_by_whole_bars() {
        let view = ChartView::new(500);
        let (chart, counters) = linked(&view);
        let mut harness = harness(chart);
        start(&mut harness);
        update(&mut harness, 84.0, 0.0);
        assert_eq!(view.pan_bars(), 80, "84 pt at 520 pt over 500 bars");
        update(&mut harness, -168.0, 0.0);
        assert_eq!(view.pan_bars(), 0, "the newest bar stops a pan back");
        end(&mut harness);
        assert_eq!(read(&counters.input_events), 4, "every phase clones");
    }

    #[test]
    fn a_pan_carries_its_fraction_of_a_bar() {
        let view = ChartView::new(500);
        let (chart, _) = linked(&view);
        let mut harness = harness(chart);
        start(&mut harness);
        update(&mut harness, 0.78, 0.0);
        assert_eq!(view.pan_bars(), 0, "three quarters of a 1.04 pt bar");
        update(&mut harness, 0.78, 0.0);
        assert_eq!(view.pan_bars(), 1, "the two fractions make a whole bar");
        end(&mut harness);
    }

    #[test]
    fn a_pan_stops_at_the_oldest_resident_bar() {
        let view = ChartView::new(500);
        let (chart, _) = linked(&view);
        let mut harness = harness(chart);
        start(&mut harness);
        update(&mut harness, 10_000.0, 0.0);
        assert_eq!(view.pan_bars(), RESIDENT_BARS - 500);
        end(&mut harness);
    }

    #[test]
    fn a_pinch_out_and_back_returns_to_its_zoom() {
        let view = ChartView::new(80);
        let (chart, _) = linked(&view);
        let mut harness = harness(chart);
        start(&mut harness);
        let out = ((1.0_f64 / 25.0).powf(1.0 / 60.0) - 1.0) as f32;
        for _ in 0..60 {
            update(&mut harness, 0.0, out);
        }
        assert_eq!(view.visible(), 2_000);
        let back = (25.0_f64.powf(1.0 / 60.0) - 1.0) as f32;
        for _ in 0..60 {
            update(&mut harness, 0.0, back);
        }
        assert_eq!(view.visible(), 80);
        end(&mut harness);
    }

    #[test]
    fn dragging_the_price_axis_scales_the_range_until_release() {
        let view = ChartView::new(500);
        let (chart, counters) = linked(&view);
        let mut harness = harness(chart);
        press_at(&mut harness, true, 580.0, 100.0);
        assert!(
            harness.container().interaction_state().captured().is_some(),
            "the press on the axis captures the pointer"
        );
        move_pointer(&mut harness, 580.0, 200.0);
        assert!(
            (view.price_scale() - std::f64::consts::E).abs() < 0.01,
            "100 pt down widens the range by e: {}",
            view.price_scale()
        );
        press_at(&mut harness, false, 580.0, 200.0);
        assert_eq!(
            harness.container().interaction_state().captured(),
            None,
            "the release ends the capture"
        );
        move_pointer(&mut harness, 580.0, 300.0);
        assert!((view.price_scale() - std::f64::consts::E).abs() < 0.01);
        assert_eq!(read(&counters.input_events), 4);
    }

    #[test]
    fn any_button_release_ends_the_axis_drag_with_its_capture() {
        let view = ChartView::new(500);
        let (chart, _) = linked(&view);
        let mut harness = harness(chart);
        press_at(&mut harness, true, 580.0, 100.0);
        for pressed in [true, false] {
            let _ = harness
                .container_mut()
                .handle_input_outcome(InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed,
                    modifiers: Modifiers::empty(),
                    x: 580.0,
                    y: 100.0,
                    timestamp: EventTimestamp::now(),
                });
        }
        assert_eq!(
            harness.container().interaction_state().captured(),
            None,
            "kui releases a capture on any button's release"
        );
        move_pointer(&mut harness, 580.0, 200.0);
        assert!(
            (view.price_scale() - 1.0).abs() < 1e-9,
            "a hover after the capture ended scales nothing: {}",
            view.price_scale()
        );
    }

    #[test]
    fn losing_the_capture_ends_the_axis_drag() {
        let view = ChartView::new(500);
        let (chart, _) = linked(&view);
        let mut harness = harness(chart);
        press_at(&mut harness, true, 580.0, 100.0);
        let _ = harness
            .container_mut()
            .handle_input_outcome(InputEvent::WindowFocusLost {
                timestamp: EventTimestamp::now(),
            });
        move_pointer(&mut harness, 580.0, 200.0);
        assert!(
            (view.price_scale() - 1.0).abs() < 1e-9,
            "a hover after the blur took the capture scales nothing: {}",
            view.price_scale()
        );
    }

    #[test]
    fn the_cursor_names_the_axis_a_drawing_and_the_plot() {
        let (chart, _feed, _) = chart();
        let mut harness = harness(chart);
        let size = Size::new(600.0, 450.0);
        let (from, to) = paint::drawing_segment(paint::price_pane(size), 3);
        let plot = paint::plot_area(size);
        for (at, expected) in [
            (Point::new(580.0, 100.0), CursorStyle::ResizeNorthSouth),
            (
                Point::new((from.x + to.x) * 0.5, (from.y + to.y) * 0.5),
                CursorStyle::Grab,
            ),
            (
                Point::new(plot.right() - 2.0, plot.bottom() - 2.0),
                CursorStyle::Crosshair,
            ),
        ] {
            move_pointer(&mut harness, at.x, at.y);
            harness.pump();
            assert_eq!(harness.current_cursor(), expected, "at {at:?}");
        }
    }
}
