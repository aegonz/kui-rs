//! Regression: a view that runs layout every frame (charts) but whose
//! interactive element bounds are stationary must neither re-walk nor reload
//! the spatial R-trees on each frame.
//!
//! Completed layout refreshes routing identity but leaves the previous spatial
//! frame lazily stale. Current-geometry queries use the live tree; entry
//! collection and `bulk_load` wait until a positional operation actually needs
//! an indexed frame.
//!
//! `spatial_index_rebuild_invocations` counts entry-collection walks and
//! `spatial_index_bulk_rebuilds` counts actual R-tree loads. Both stay flat
//! across chart-only frames; the next click performs one deferred walk, whose
//! unchanged entries still skip `bulk_load`.

use kui::component::layout::{HStack, VStack};
use kui::component::primitives::TextView;
use kui::component::{
    BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventOutcome, InputEvent,
    InteractionModifiers, LayoutCtx, RebuildOutcome, View, VisualModifiers,
};
use kui::frame::Lane;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::overlay::{BarrierBehavior, OverlayRoute, Placement};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::{AnyView, Reactive, ReactiveContext};
use kui_test::Harness;

/// A fixed-size interactive button. Records left-button presses so the
/// test can confirm hit-testing still routes to it after skip frames.
struct FixedButtonElement {
    id: ElementId,
    presses: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct FixedButtonView {
    id: ElementId,
    presses: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl View for FixedButtonView {
    type Element = FixedButtonElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FixedButtonElement {
            id: self.id,
            presses: self.presses.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.presses = self.presses.clone();
        element.dirty.clear_all();
        false
    }
}

impl Element for FixedButtonElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(80.0, 40.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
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
}

impl EventHandler for FixedButtonElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if let InputEvent::MouseButton { pressed: true, .. } = event {
            self.presses
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return EventOutcome::handled();
        }
        EventOutcome::ignored()
    }
}

/// A "chart-like" leaf: re-measures to a *constant* size every frame but
/// reports `ContentChanged` and marks itself layout-dirty, so the
/// container relayouts each frame without a structural change and
/// without moving its siblings. This is the shape that makes the outer
/// spatial frame stale while interactive bounds stay put. (The per-frame
/// rebuild is driven by an `Observable` read in a reactive scope, not here.)
struct ConstantChartElement {
    id: ElementId,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct ConstantChartView {
    id: ElementId,
}

impl View for ConstantChartView {
    type Element = ConstantChartElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ConstantChartElement {
            id: self.id,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        _ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        element.dirty.clear_all();
        element.dirty.mark_layout();
        RebuildOutcome::ContentChanged
    }
}

impl Element for ConstantChartElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Constant size: siblings never move.
        Size::new(200.0, 120.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

#[test]
fn stationary_chart_frames_defer_spatial_walk_and_bulk_rebuild() {
    let button_id = ElementId::new();
    let chart_id = ElementId::new();
    let presses = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tick = Observable::new(0u64);

    let button_presses = presses.clone();
    let tick_for_view = tick.clone();
    let mut h = Harness::new(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            // Read the tick so a per-frame `set` re-runs this scope; the
            // value never influences layout, so all measured sizes are
            // constant and no element's bounds move between frames.
            let _ = ctx.read(&tick_for_view);
            let chart: Box<dyn AnyView> = Box::new(ConstantChartView { id: chart_id });
            let button: Box<dyn AnyView> = Box::new(FixedButtonView {
                id: button_id,
                presses: button_presses.clone(),
            });
            let label: Box<dyn AnyView> = Box::new(TextView::new("static"));
            VStack::new(vec![chart, button, label])
        }))
    });
    h.pump_until_idle();

    let after_mount_walks = h.spatial_index_rebuild_invocations();
    let after_mount_bulk = h.spatial_index_bulk_rebuilds();
    assert!(
        after_mount_bulk > 0,
        "initial mount must load the trees (got {after_mount_bulk})"
    );

    // Drive 8 "chart frames": each bumps the scope-read tick (forcing a
    // rebuild → ContentChanged → relayout) but no element's bounds move.
    for i in 1..=8u64 {
        tick.set(i);
        h.pump_until_idle();
    }

    let walks = h.spatial_index_rebuild_invocations() - after_mount_walks;
    let bulk = h.spatial_index_bulk_rebuilds() - after_mount_bulk;

    assert_eq!(
        walks, 0,
        "chart-only layout frames must defer spatial entry collection"
    );
    assert_eq!(
        bulk, 0,
        "chart-only layout frames must not reload either R-tree"
    );

    // Hit-testing still routes to the button after the skip frames.
    let bounds = h
        .bounds_of(button_id)
        .expect("button must have recorded bounds");
    let centre = bounds.center();
    h.click_at(centre.x, centre.y);
    assert_eq!(
        presses.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "click at the button centre must resolve after deferred spatial frames"
    );
    assert!(
        h.spatial_index_rebuild_invocations() > after_mount_walks,
        "the first positional event must materialize the deferred spatial frame"
    );
    assert_eq!(
        h.spatial_index_bulk_rebuilds(),
        after_mount_bulk,
        "stationary entries must still skip bulk_load when the deferred walk runs"
    );
}

#[test]
fn stationary_chart_frames_with_unchanged_popup_still_defer_spatial_walk() {
    let button_id = ElementId::new();
    let chart_id = ElementId::new();
    let presses = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tick = Observable::new(0u64);

    let button_presses = presses.clone();
    let tick_for_view = tick.clone();
    let mut h = Harness::new(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(&tick_for_view);
            let chart: Box<dyn AnyView> = Box::new(ConstantChartView { id: chart_id });
            let button: Box<dyn AnyView> = Box::new(FixedButtonView {
                id: button_id,
                presses: button_presses.clone(),
            });
            let label: Box<dyn AnyView> = Box::new(TextView::new("static"));
            VStack::new(vec![chart, button, label]).overlay_stack(|stack| {
                stack.push(
                    1,
                    OverlayRoute::popup(
                        Rect::from_xywh(260.0, 20.0, 80.0, 30.0),
                        Placement::BottomStart,
                        std::sync::Arc::new(|| {
                            Box::new(TextView::new("open popup")) as Box<dyn AnyView>
                        }),
                    )
                    .barrier(BarrierBehavior::None),
                );
            })
        }))
    });
    h.pump_until_idle();

    let after_mount_walks = h.spatial_index_rebuild_invocations();
    let after_mount_bulk = h.spatial_index_bulk_rebuilds();
    for i in 1..=8u64 {
        tick.set(i);
        h.pump_until_idle();
    }

    assert_eq!(
        h.spatial_index_rebuild_invocations() - after_mount_walks,
        0,
        "an unchanged live popup must not make chart-only frames collect spatial entries",
    );
    assert_eq!(
        h.spatial_index_bulk_rebuilds() - after_mount_bulk,
        0,
        "an unchanged live popup must not make chart-only frames reload R-trees",
    );
}

#[test]
fn same_id_hit_test_contract_toggle_is_respected_before_layout() {
    let button_id = ElementId::new();
    let presses = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let enabled = Observable::new(true);
    let button_presses = presses.clone();
    let enabled_for_view = enabled.clone();
    let mut h = Harness::new(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let enabled = ctx.read(&enabled_for_view);
            VStack::new((
                FixedButtonView {
                    id: button_id,
                    presses: button_presses.clone(),
                }
                .allows_hit_testing(enabled),
                TextView::new("filler"),
            ))
        }))
    });
    h.pump_until_idle();
    let point = h.bounds_of(button_id).expect("button has bounds").center();

    enabled.set(false);
    assert!(
        h.container_mut().rebuild(),
        "the contract toggle must rebuild before the test dispatches input",
    );
    // A window lays out in the frame that rebuilt; the input lands first, as here.
    h.request_frame(Lane::Layout);
    let timestamp = h.next_timestamp();
    h.dispatch(InputEvent::MouseButton {
        button: kui::input::MouseButton::Left,
        pressed: true,
        x: point.x,
        y: point.y,
        modifiers: kui::input::Modifiers::default(),
        timestamp,
    });

    assert_eq!(
        presses.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the pre-toggle R-tree CLICK capability must not dispatch into the same-id disabled element",
    );
}

#[test]
fn reorder_and_hit_test_revocation_in_one_rebuild_miss_before_layout() {
    let id_a = ElementId::new();
    let id_b = ElementId::new();
    let presses_a = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let presses_b = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let swapped = Observable::new(false);
    let a_enabled = Observable::new(true);

    let factory_presses_a = presses_a.clone();
    let factory_presses_b = presses_b.clone();
    let factory_swapped = swapped.clone();
    let factory_a_enabled = a_enabled.clone();
    let mut h = Harness::new(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let swapped = ctx.read(&factory_swapped);
            let a_enabled = ctx.read(&factory_a_enabled);
            let a: Box<dyn AnyView> = Box::new(
                FixedButtonView {
                    id: id_a,
                    presses: factory_presses_a.clone(),
                }
                .allows_hit_testing(a_enabled)
                .key("a"),
            );
            let b: Box<dyn AnyView> = Box::new(
                FixedButtonView {
                    id: id_b,
                    presses: factory_presses_b.clone(),
                }
                .key("b"),
            );
            if swapped {
                HStack::new(vec![b, a])
            } else {
                HStack::new(vec![a, b])
            }
        }))
    });
    h.pump_until_idle();
    let old_a_center = h.bounds_of(id_a).expect("A has initial bounds").center();
    let timestamp = h.next_timestamp();
    h.dispatch(InputEvent::MouseMoved {
        x: old_a_center.x,
        y: old_a_center.y,
        timestamp,
    });

    swapped.set(true);
    a_enabled.set(false);
    assert!(
        h.container_mut().rebuild(),
        "the combined topology and contract change must reconcile",
    );
    // A window lays out in the frame that rebuilt; the input lands first, as here.
    h.request_frame(Lane::Layout);
    let timestamp = h.next_timestamp();
    h.dispatch(InputEvent::MouseButton {
        button: kui::input::MouseButton::Left,
        pressed: true,
        x: old_a_center.x,
        y: old_a_center.y,
        modifiers: kui::input::Modifiers::default(),
        timestamp,
    });

    assert_eq!(
        presses_a.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the completed frame's CLICK entry must not outlive A's current hit-test contract",
    );
    assert_eq!(
        presses_b.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "mixed old geometry and new topology must not redirect the press to B",
    );
}
