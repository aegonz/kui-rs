//! The replica chart: six retained sections, a candle series and a crosshair.

pub mod model;
pub mod paint;
pub mod section;

use std::sync::Arc;

use kui::component::{
    BuildContext, DirtyFlags, DirtyKind, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, LayoutCtx, Lifecycle, View,
};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::render::RenderContext;
use kui::scheduler::{Ticker, TickerProvider};
use parking_lot::Mutex;

use self::paint::ChartGeometry;
use self::section::{ChartSections, SectionStatus};
use crate::feed::ChartFeed;
use crate::weights::ReplicaWeights;

/// The replica of client-app's `ChartElement` paint and event path.
#[derive(Clone)]
pub struct ReplicaChart {
    feed: Arc<ChartFeed>,
    visible_candles: usize,
    grid_lines: usize,
}

impl ReplicaChart {
    /// A chart over `feed`.
    pub fn new(feed: Arc<ChartFeed>, weights: &ReplicaWeights) -> Self {
        Self {
            feed,
            visible_candles: weights.visible_candles,
            grid_lines: weights.grid_lines,
        }
    }
}

impl View for ReplicaChart {
    type Element = ReplicaChartElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ReplicaChartElement {
            id: ElementId::new(),
            feed: Arc::clone(&self.feed),
            visible_candles: self.visible_candles,
            grid_lines: self.grid_lines,
            sections: Mutex::new(ChartSections::new()),
            crosshair: None,
            forming_wake: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        let changed = !Arc::ptr_eq(&element.feed, &self.feed);
        if changed {
            element.feed = Arc::clone(&self.feed);
            element.dirty.mark_paint();
        }
        changed
    }
}

/// Element of [`ReplicaChart`].
pub struct ReplicaChartElement {
    id: ElementId,
    feed: Arc<ChartFeed>,
    visible_candles: usize,
    grid_lines: usize,
    sections: Mutex<ChartSections>,
    crosshair: Option<Point>,
    forming_wake: Option<Ticker>,
    dirty: DirtyFlags,
}

impl ReplicaChartElement {
    /// Each section's last outcome.
    pub fn section_statuses(&self) -> [SectionStatus; 6] {
        self.sections.lock().statuses()
    }
}

impl Element for ReplicaChartElement {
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
        // MR-21: client-app clones its ChartModel on every live paint.
        let model = self.feed.snapshot();
        let visible = model.visible(self.visible_candles);
        let geometry = ChartGeometry::new(size, visible, model.scroll_px);
        self.sections
            .lock()
            .render(ctx, &geometry, &model, visible, self.grid_lines);
        paint::paint_candles(ctx, &geometry, visible);
        if let Some(at) = self.crosshair {
            paint::paint_crosshair(ctx, &geometry, at, &model);
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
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

impl EventHandler for ReplicaChartElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseMoved { x, y, .. } => {
                self.crosshair = Some(Point::new(x - bounds.origin.x, y - bounds.origin.y));
                EventOutcome::redraw()
            }
            InputEvent::MouseLeft { .. } => {
                self.crosshair = None;
                EventOutcome::redraw()
            }
            _ => EventOutcome::ignored(),
        }
    }
}

impl Lifecycle for ReplicaChartElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let Some(registry) = ctx.dirty_registry().map(Arc::clone) else {
            return;
        };
        self.feed.attach(Arc::clone(&registry), self.id);
        if self.feed.config().forming_wake {
            // client-app's FormingSettleWake: a render-only continuous ticker
            // that marks the chart for paint every frame while ticks flow.
            let id = self.id;
            self.forming_wake = Some(
                ctx.scheduler()
                    .new_ticker(Box::new(move |_| {
                        registry.mark_dirty_with_kind(id, DirtyKind::Paint);
                    }))
                    .render_only()
                    .continuous()
                    .label("canary.forming_settle")
                    .start(),
            );
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.forming_wake = None;
        self.feed.detach(self.id);
    }
}
