//! LazyVStack - Virtualized vertical list.
//!
//! A virtualized list that only renders items currently visible in the viewport.
//! This is essential for displaying large datasets efficiently.
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::LazyVStack;
//!
//! let items: Vec<String> = (0..10000).map(|i| format!("Item {}", i)).collect();
//!
//! LazyVStack::new(items, 32.0, |item| {
//!     TextView::new(item)
//! })
//! ```

use crate::component::ElementNode;
use rustc_hash::FxHashMap;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Instant;

use crate::animation::{AnimationChannel, AnimationPolicy, AnimationSpec, AnimationSpecError};
use crate::component::{
    BuildContext, Element, EventHandler, EventOutcome, Lifecycle, PointerGestureEvent,
    PointerSignalEvent, RebuildOutcome, ScrollReveal, View,
};
use crate::input::{Key, KeyboardEvent, NamedKey, ScrollSource};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size, Transform2D};
use crate::lifecycle::{LifecycleContext, MountContext, RuntimeContext};
use crate::reactive::DirtyRegistry;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::scheduler::{SchedulerBinding, Ticker, TickerProvider};
use crate::state::StateStorage;
use parking_lot::RwLock;

use super::scroll_physics::{MomentumState, ScrollPhysics};
use super::scroll_view::ScrollOffset;

/// A virtualized vertical stack.
///
/// Only renders items that are visible in the viewport, making it efficient
/// for large lists.
pub struct LazyVStack<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    /// The data items.
    items: Vec<T>,
    /// Height of each item (fixed for virtualization).
    item_height: f32,
    /// View builder function.
    view_fn: F,
    /// Kinetic / momentum scrolling configuration.
    physics: ScrollPhysics,
    /// Phantom data for V.
    _phantom: PhantomData<V>,
}

impl<T, V, F> LazyVStack<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    /// Create a new lazy vertical stack.
    ///
    /// # Arguments
    ///
    /// * `items` - The data items to display
    /// * `item_height` - Fixed height for each item (required for virtualization)
    /// * `view_fn` - Function to create a view for each item
    pub fn new(items: Vec<T>, item_height: f32, view_fn: F) -> Self {
        Self {
            items,
            item_height,
            view_fn,
            physics: ScrollPhysics::default(),
            _phantom: PhantomData,
        }
    }

    /// Override the scroll-physics configuration.
    #[must_use]
    pub fn physics(mut self, physics: ScrollPhysics) -> Self {
        self.physics = physics;
        self
    }

    /// Get the number of items.
    #[inline]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Check if empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Element for LazyVStack.
pub struct LazyVStackElement<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    /// Stable element id.
    id: ElementId,
    /// The data items.
    items: Vec<T>,
    /// Height of each item.
    item_height: f32,
    /// View builder function.
    view_fn: F,
    /// Currently rendered elements (stored as boxed trait objects for children() access).
    rendered_elements: Vec<ElementNode>,
    /// LOCAL bounds for each rendered element (parallel to rendered_elements).
    rendered_bounds: Vec<Rect>,
    /// Maps item index to slot in rendered_elements.
    item_to_slot: FxHashMap<usize, usize>,
    /// Maps slot to item index.
    slot_to_item: Vec<usize>,
    /// Current scroll offset.
    scroll_offset: f32,
    /// Viewport height.
    viewport_height: f32,
    /// Last authoritative bounded viewport height. Natural-size probes render
    /// from zero but retain this extent so a terminal Cancel can discard
    /// rubber-band stretch without erasing the valid latent bounded offset.
    last_bounded_viewport_height: Option<f32>,
    /// Whether the last height proposal was authoritative. An unbounded
    /// natural-size pass preserves stored scroll but renders from zero.
    last_layout_bounded_height: bool,
    /// First visible index.
    first_visible: usize,
    /// Last visible index (exclusive).
    last_visible: usize,
    /// Kinetic momentum state machine.
    momentum: MomentumState,
    /// Residual bank for sub-threshold precise deltas (audit C-076):
    /// slow trackpad scrolls integrate instead of being discarded.
    precise_delta_bank: crate::input::PreciseDeltaBank,
    /// Per-window scheduler binding, captured on mount. Used to attach
    /// the momentum ticker and as the time source for public APIs
    /// called outside layout / event paths.
    scheduler: Option<Arc<SchedulerBinding>>,
    /// Mount context retained while this element is live (`Some` between
    /// `on_mount` and `on_unmount`, doubling as the mounted flag). Rows
    /// are built on demand by `update_visible_range` — from BOTH
    /// `View::rebuild` and `Element::layout` (a scroll drives the layout
    /// path) — long after the reconciler's mount walk has passed, so the
    /// element deep-mounts them itself via [`Reconciler::mount_tree`]
    /// with this context. The layout-time `BuildContext` cannot
    /// synthesize one, so both paths use the retained context.
    mount_ctx: Option<MountContext>,
    /// Layout-affecting ticker, live exactly while momentum is in
    /// flight. Callback is a no-op — momentum sampling happens in
    /// `Element::layout::tick_momentum` against the binding's
    /// `current_frame_time`.
    momentum_ticker: Option<Ticker>,
    /// Best-known frame time observed by the element. Updated at the
    /// top of every layout pass and on each event. Public imperative
    /// APIs (`set_scroll_offset`, `scroll_to_index`, …) feed this
    /// timestamp into `MomentumState::cancel`, keeping wall-clock reads
    /// centralized in the host/scheduler boundary.
    last_frame_time: Instant,
    /// Most recently resolved motion policy. Event-driven smooth-wheel and
    /// spring-back paths use this cached layout value.
    current_animation_policy: AnimationPolicy,
    /// State plumbing captured at build/rebuild so the layout-time
    /// item builder can construct a [`BuildContext::with_state_support`]
    /// — interactive composites (Button, Checkbox, …) require it and
    /// no longer accept a bare `BuildContext::new` (ADR-008 fail-fast).
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
    redraw_signal: Option<crate::scheduler::RedrawSignal>,
    /// Phantom for V (no longer stored directly, but needed for view_fn return type).
    _phantom: PhantomData<V>,
}

impl<T, V, F> View for LazyVStack<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    type Element = LazyVStackElement<T, V, F>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        LazyVStackElement {
            id: ElementId::new(),
            items: self.items.clone(),
            item_height: self.item_height,
            view_fn: self.view_fn.clone(),
            rendered_elements: Vec::new(),
            rendered_bounds: Vec::new(),
            item_to_slot: FxHashMap::default(),
            slot_to_item: Vec::new(),
            scroll_offset: 0.0,
            viewport_height: 0.0,
            last_bounded_viewport_height: None,
            last_layout_bounded_height: false,
            first_visible: 0,
            last_visible: 0,
            momentum: MomentumState::new(self.physics),
            precise_delta_bank: crate::input::PreciseDeltaBank::default(),
            scheduler: None,
            mount_ctx: None,
            momentum_ticker: None,
            last_frame_time: ctx.animation_time(),
            current_animation_policy: AnimationPolicy::default(),
            state_storage: ctx.state_storage().cloned(),
            dirty_registry: ctx.dirty_registry().cloned(),
            redraw_signal: ctx.redraw_signal().cloned(),
            _phantom: PhantomData,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): an item-set replacement
    /// tears down and rebuilds the rendered rows (structural);
    /// same-length in-place item updates re-reconcile retained rows
    /// (content). Rows materialized during layout windowing are indexed
    /// by the spatial walk's fresh-id path (G1 step 1).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let items_changed = element.items.len() != self.items.len();
        element.items = self.items.clone();
        element.item_height = self.item_height;
        element.view_fn = self.view_fn.clone();
        element.momentum.set_physics(self.physics);
        // Refresh layout-time state-support cache in case the parent's
        // BuildContext threading changed.
        element.state_storage = ctx.state_storage().cloned();
        element.dirty_registry = ctx.dirty_registry().cloned();
        element.redraw_signal = ctx.redraw_signal().cloned();

        let mut rows_outcome = RebuildOutcome::NoChange;
        if items_changed {
            // The item set was replaced: every rendered row is dropped, so
            // each one must go through the blessed deep teardown first —
            // a bare clear() would leak the rows' observable subscriptions
            // and state slots under never-recycled ElementIds.
            let (storage, runtime) = element.teardown_conveyance(ctx);
            element.teardown_all_rows(storage.as_ref(), &runtime);
        } else {
            // Same-length replacement (in-place update, sort, equal-count
            // filter): every rendered row is RETAINED —
            // `update_visible_range` only builds indices absent from
            // `item_to_slot` — so each row must be reconciled against the
            // new item data here, or visible rows keep displaying the old
            // items forever (audit H1).
            rows_outcome = element.reconcile_retained_rows(ctx);
        }

        // Update visible range
        element.update_visible_range(ctx);

        if items_changed {
            RebuildOutcome::StructureChanged
        } else {
            // Merge the retained rows' outcome (audit G1 residual): a
            // row-INTERNAL type switch on a same-length update is a true
            // topology mutation and must reach structural_version, not
            // decay to ContentChanged here.
            rows_outcome
        }
    }
}

impl<T, V, F> Element for LazyVStackElement<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let now = ctx.animation_time();
        self.last_frame_time = now;
        self.current_animation_policy = ctx.animation_policy();
        self.promote_pending_momentum(now);
        self.consume_momentum_updates();

        // Total height is items * item_height
        let total_height = self.items.len() as f32 * self.item_height;
        // For unbounded height (parent measuring natural height), pretend the
        // viewport equals total_height so update_visible_range's visible_count
        // stays bounded — INFINITY would overflow when cast to usize a few
        // lines down.
        self.last_layout_bounded_height = constraints.has_bounded_height();
        self.viewport_height = if self.last_layout_bounded_height {
            self.last_bounded_viewport_height = Some(constraints.max.height);
            constraints.max.height
        } else {
            total_height
        };

        // Skip clamping when the height axis is unbounded — that path is a
        // parent measuring our natural height. viewport_height = INFINITY
        // makes max_scroll = 0, which would snap a live scroll back to 0.
        // The next bounded layout pass clamps properly.
        if self.last_layout_bounded_height {
            let max_scroll = (total_height - self.viewport_height).max(0.0);
            let physics = *self.momentum.physics();
            if physics.rubber_band {
                let crossed_edge = self.scroll_offset < 0.0 || self.scroll_offset > max_scroll;
                if crossed_edge && self.momentum.is_decaying() {
                    let target = self.scroll_offset.clamp(0.0, max_scroll);
                    if let Some(animation) = physics
                        .spring_back_animation()
                        .resolve(self.current_animation_policy, AnimationChannel::Motion)
                    {
                        self.momentum
                            .animate_y_to(target, self.scroll_offset, animation);
                    } else {
                        self.momentum.cancel();
                        self.scroll_offset = target;
                    }
                }
                let cap = physics.max_overscroll;
                self.scroll_offset = self.scroll_offset.clamp(-cap, max_scroll + cap);
            } else {
                let pre_clamp = self.scroll_offset;
                self.scroll_offset = self.scroll_offset.clamp(0.0, max_scroll);
                if self.momentum.is_active() && self.scroll_offset != pre_clamp {
                    self.momentum.cancel();
                }
            }
        }

        // Update visible range. Items may include interactive composites
        // (Button, Checkbox, …) that require a state-supporting
        // BuildContext, so we promote the bare `new` to
        // `with_state_support` whenever the parent supplied the
        // plumbing at build/rebuild time.
        let env = ctx.environment();
        let mut build_ctx = match (
            self.state_storage.as_ref(),
            self.dirty_registry.as_ref(),
            self.redraw_signal.as_ref(),
        ) {
            (Some(storage), Some(registry), Some(signal)) => BuildContext::with_state_support(
                env,
                registry.clone(),
                storage.clone(),
                signal.clone(),
            ),
            _ => BuildContext::new(env),
        };
        build_ctx.consume_reconcile_outcomes_in_layout();
        build_ctx.set_runtime_context(ctx.runtime_context().cloned().or_else(|| {
            self.mount_ctx
                .as_ref()
                .map(|mount| mount.runtime_context().clone())
        }));
        self.update_visible_range(&mut build_ctx);

        // Own width: fill the bounded width axis, else a default. Computed
        // before laying out children so item constraints (and the folded-in
        // local bounds) can use the resolved width.
        let own_width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            100.0 // Default width
        };

        // layout-v2: each visible item gets a LOOSE height box (`[0,
        // item_height]`), not a height-tight `Exact(item_height)`. The row's
        // slot is always rendered at the full `item_height` (see the
        // `rendered_bounds` / `render` paths below), so the row's measured
        // height does not affect the layout — but an intrinsically-sized row
        // (e.g. a `Button.fixed_size(_, 28)` that treats `Exact` as a CEILING)
        // would report 28 under a tight `Exact(32)` and trip the owner's
        // `constrain(returned) == returned` invariant. A loose height lets the
        // row keep its natural height while the slot stays `item_height`. The
        // width range is the parent's, preserved as before.
        let item_constraints = BoxConstraints::new(
            Size::new(constraints.min.width, 0.0),
            Size::new(constraints.max.width, self.item_height),
        );

        // Layout visible items. `ctx.layout_child` lays out each child's whole
        // subtree, so we no longer recurse via `layout_children`.
        for index in self.first_visible..self.last_visible {
            if let Some(&slot) = self.item_to_slot.get(&index)
                && let Some(element) = self.rendered_elements.get_mut(slot)
            {
                ctx.layout_child(element, item_constraints, /* parent_uses_size */ true);
            }
        }

        // Record each rendered child's LOCAL bounds (relative to the stack
        // origin, before the scroll
        // transform) in `rendered_bounds` (our `cached_child_bounds`).
        let effective_scroll_offset = self.effective_scroll_offset();
        for (slot, &item_index) in self.slot_to_item.iter().enumerate() {
            let local_y = item_index as f32 * self.item_height - effective_scroll_offset;
            let local_bounds = Rect::from_xywh(0.0, local_y, own_width, self.item_height);
            if let Some(bounds) = self.rendered_bounds.get_mut(slot) {
                *bounds = local_bounds;
            }
        }

        constraints.constrain(Size::new(own_width, self.viewport_height.min(total_height)))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let bounds = Rect::new(Point::ZERO, size);
        ctx.push_clip(bounds);

        for index in self.first_visible..self.last_visible {
            if let Some(&slot) = self.item_to_slot.get(&index)
                && let Some(element) = self.rendered_elements.get(slot)
            {
                let y = index as f32 * self.item_height - self.effective_scroll_offset();
                let item_size = Size::new(size.width, self.item_height);
                ctx.push_transform(Transform2D::translate(0.0, y));
                element.render_culled(ctx, item_size);
                ctx.pop_transform();
            }
        }

        ctx.pop_clip();
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }

    /// `render` clips rows to the viewport (`push_clip(bounds)`), so
    /// hit testing clamps descendant hit regions the same way (audit
    /// C-013): overscan-realized rows with out-of-viewport bounds must
    /// not be clickable at their virtual position.
    fn clips_content(&self) -> bool {
        true
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.rendered_elements
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.rendered_elements
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.rendered_bounds
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl<T, V, F> EventHandler for LazyVStackElement<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        self.apply_scroll(
            crate::input::ScrollInput::from_signal(event),
            event.timestamp().instant,
        )
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        self.apply_scroll(
            crate::input::ScrollInput::from_gesture(event),
            event.timestamp().instant,
        )
    }

    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: Instant,
        _bounds: Rect,
    ) -> EventOutcome {
        let KeyboardEvent::Pressed {
            key: Key::Named(key),
            modifiers,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        if modifiers.control || modifiers.alt || modifiers.super_key {
            return EventOutcome::ignored();
        }
        let max_scroll = (self.content_height() - self.viewport_height).max(0.0);
        if !self.last_layout_bounded_height || max_scroll <= f32::EPSILON {
            return EventOutcome::ignored();
        }
        let target = match key {
            NamedKey::ArrowUp => self.scroll_offset - 40.0,
            NamedKey::ArrowDown => self.scroll_offset + 40.0,
            NamedKey::PageUp => self.scroll_offset - self.viewport_height,
            NamedKey::PageDown => self.scroll_offset + self.viewport_height,
            NamedKey::Home => 0.0,
            NamedKey::End => max_scroll,
            _ => return EventOutcome::ignored(),
        };
        self.commit_direct_scroll(target, timestamp)
            .map_or_else(EventOutcome::ignored, |_| {
                EventOutcome::layout().with_layout_target(self.id)
            })
    }

    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: Instant,
    ) -> Option<ScrollReveal> {
        let target = if target_bounds.height() <= viewport_bounds.height() {
            if target_bounds.top() < viewport_bounds.top() {
                self.scroll_offset + target_bounds.top() - viewport_bounds.top()
            } else if target_bounds.bottom() > viewport_bounds.bottom() {
                self.scroll_offset + target_bounds.bottom() - viewport_bounds.bottom()
            } else {
                return None;
            }
        } else if !(viewport_bounds.top()..viewport_bounds.bottom()).contains(&target_bounds.top())
        {
            self.scroll_offset + target_bounds.top() - viewport_bounds.top()
        } else {
            return None;
        };
        let translation = self.commit_direct_scroll(target, timestamp)?;
        Some(ScrollReveal {
            outcome: EventOutcome::layout().with_layout_target(self.id),
            content_translation: translation,
        })
    }
}

impl<T, V, F> LazyVStackElement<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    fn effective_scroll_offset(&self) -> f32 {
        if self.last_layout_bounded_height {
            self.scroll_offset
        } else {
            0.0
        }
    }

    fn commit_direct_scroll(&mut self, target: f32, now: Instant) -> Option<Point> {
        if !self.last_layout_bounded_height {
            return None;
        }
        let previous = self.effective_scroll_offset();
        let max_scroll = (self.content_height() - self.viewport_height).max(0.0);
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.scroll_offset = target.clamp(0.0, max_scroll);
        let current = self.effective_scroll_offset();
        if (current - previous).abs() <= f32::EPSILON {
            return None;
        }
        self.last_frame_time = now;
        let effective_scroll_offset = self.effective_scroll_offset();
        for (slot, &item_index) in self.slot_to_item.iter().enumerate() {
            if let Some(bounds) = self.rendered_bounds.get_mut(slot) {
                bounds.origin.y = item_index as f32 * self.item_height - effective_scroll_offset;
            }
        }
        Some(Point::new(0.0, previous - current))
    }

    /// Apply a device-normalized scroll sample to the offset, running
    /// the wheel-smoothing / rubber-band / momentum logic.
    ///
    /// Shared by the wheel (`on_pointer_signal`) and trackpad
    /// (`on_pointer_gesture`) channels so both devices drive one code
    /// path. `now` is the originating event's timestamp (real-time
    /// input), threaded into the momentum tracker.
    // The phase, smoothing, banking, and spring-back branches share ordering
    // invariants; keeping the state machine linear mirrors ScrollView's path.
    #[allow(clippy::too_many_lines)]
    fn apply_scroll(&mut self, input: crate::input::ScrollInput, now: Instant) -> EventOutcome {
        self.last_frame_time = now;
        if !self.last_layout_bounded_height {
            if matches!(input.phase, crate::input::TouchPhase::Cancelled) {
                self.precise_delta_bank.reset();
                self.momentum.cancel();
                if let Some(viewport_height) = self.last_bounded_viewport_height {
                    let max_scroll = (self.content_height() - viewport_height).max(0.0);
                    self.scroll_offset = self.scroll_offset.clamp(0.0, max_scroll);
                }
                self.refresh_momentum_ticker();
            }
            // A natural-size list has no scrollable viewport. Leave its latent
            // bounded offset untouched for ordinary input and let the sample
            // chain to an outer surface. Cancel is handled above as state-only
            // recovery against the last authoritative bounded viewport.
            return EventOutcome::ignored();
        }
        let physics = *self.momentum.physics();
        let max_scroll =
            (self.items.len() as f32 * self.item_height - self.viewport_height).max(0.0);
        let previous = self.scroll_offset;
        let allows_overscroll = physics.rubber_band && input.source == ScrollSource::Trackpad;
        if matches!(
            input.phase,
            crate::input::TouchPhase::Started
                | crate::input::TouchPhase::Ended
                | crate::input::TouchPhase::Cancelled
        ) {
            self.precise_delta_bank.reset();
        }
        let overscroll_cap = if allows_overscroll {
            physics.max_overscroll
        } else {
            0.0
        };
        let accept_y = max_scroll > 0.5
            && crate::input::can_consume_offset_delta(
                self.scroll_offset,
                -input.dy,
                max_scroll,
                overscroll_cap,
            );
        let banked = self
            .precise_delta_bank
            .apply_filtered(0.0, input.dy, false, accept_y);
        let dy = banked.dy;

        // Wheel-smoothing path: route discrete `Lines` clicks through a tween.
        let wheel_smoothing = physics.smooth_wheel
            && input.source == ScrollSource::Wheel
            && matches!(input.phase, crate::input::TouchPhase::Moved);
        if wheel_smoothing
            && let Some(wheel_animation) = self
                .momentum
                .resolved_wheel_animation(self.current_animation_policy)
        {
            if dy != 0.0 {
                let active = self.momentum.add_wheel_delta(
                    0.0,
                    -dy,
                    ScrollOffset::new(0.0, self.scroll_offset),
                    ScrollOffset::new(0.0, max_scroll),
                    wheel_animation,
                );
                self.refresh_momentum_ticker();
                return if active {
                    EventOutcome::layout().with_layout_target(self.id)
                } else if banked.owns_sample {
                    EventOutcome::handled()
                } else {
                    EventOutcome::ignored()
                };
            }
            return if banked.owns_sample {
                EventOutcome::handled()
            } else {
                EventOutcome::ignored()
            };
        }

        match input.phase {
            crate::input::TouchPhase::Started => self.momentum.cancel(),
            crate::input::TouchPhase::Moved => {
                self.momentum.interrupt_animated_motion();
            }
            crate::input::TouchPhase::Ended => {}
            crate::input::TouchPhase::Cancelled => self.momentum.cancel(),
        }

        // Direct-apply path with optional rubber-band resistance.
        let mut applied_dy = 0.0_f32;
        if dy != 0.0 {
            let raw = -dy;
            let resisted = if allows_overscroll {
                physics.rubber_band_delta(self.scroll_offset, raw, 0.0, max_scroll)
            } else {
                raw
            };
            self.scroll_offset += resisted;
            if !allows_overscroll {
                self.scroll_offset = self.scroll_offset.clamp(0.0, max_scroll);
            }
            applied_dy = self.scroll_offset - previous;
        }

        if matches!(input.phase, crate::input::TouchPhase::Cancelled) {
            // Cancellation cannot leave a rubber-band offset for a future
            // layout or launch a recovery animation.
            self.scroll_offset = self.scroll_offset.clamp(0.0, max_scroll);
            applied_dy = self.scroll_offset - previous;
        }

        self.momentum.note_scroll(
            0.0,
            applied_dy,
            input.phase,
            input.source,
            ScrollOffset::new(0.0, self.scroll_offset),
            now,
        );

        // Spring-back on Ended if rubber-band left the offset stretched.
        if allows_overscroll && matches!(input.phase, crate::input::TouchPhase::Ended) {
            let target = self.scroll_offset.clamp(0.0, max_scroll);
            if (target - self.scroll_offset).abs() > f32::EPSILON && !self.momentum.is_decaying() {
                if let Some(animation) = physics
                    .spring_back_animation()
                    .resolve(self.current_animation_policy, AnimationChannel::Motion)
                {
                    self.momentum
                        .animate_y_to(target, self.scroll_offset, animation);
                } else {
                    self.momentum.cancel();
                    self.scroll_offset = target;
                }
            }
        }

        self.refresh_momentum_ticker();

        if (self.scroll_offset - previous).abs() <= f32::EPSILON {
            return if banked.owns_sample {
                EventOutcome::handled()
            } else {
                EventOutcome::ignored()
            };
        }

        // Update rendered_bounds to reflect the new scroll position.
        // Visible range recycling is deferred to the requested layout pass.
        let effective_scroll_offset = self.effective_scroll_offset();
        for (slot, &item_index) in self.slot_to_item.iter().enumerate() {
            let local_y = item_index as f32 * self.item_height - effective_scroll_offset;
            if let Some(bounds) = self.rendered_bounds.get_mut(slot) {
                bounds.origin.y = local_y;
            }
        }

        EventOutcome::layout().with_layout_target(self.id)
    }
}

impl<T, V, F> Lifecycle for LazyVStackElement<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let scheduler = Arc::clone(ctx.scheduler());
        // Passive momentum ticker. Its callback attributes each layout to
        // this stack rather than using the scheduler's full-tree channel.
        let layout_marker = ctx
            .dirty_registry()
            .cloned()
            .map(|registry| (registry, self.id));
        self.momentum_ticker = Some(
            scheduler
                .new_ticker(Box::new(move |_| {
                    if let Some((registry, id)) = &layout_marker {
                        registry.record_layout_changed(*id);
                        registry.mark_dirty_with_kind(*id, crate::component::DirtyKind::Paint);
                    }
                }))
                .schedules_layout(false)
                .label("LazyVStack.momentum")
                .build(),
        );
        if let Some(registry) = ctx.dirty_registry() {
            self.momentum
                .attach(scheduler.clone(), registry.clone(), self.id);
        }
        self.scheduler = Some(scheduler);
        // Retain the mount context so rows built after this point (a
        // scroll or rebuild pulls them in via update_visible_range) can
        // be mounted the moment they are built.
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.momentum.detach();
        self.momentum_ticker = None;
        self.scheduler = None;
        self.mount_ctx = None;
    }
}

impl<T, V, F> LazyVStackElement<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    /// Update the visible range and build/destroy elements as needed.
    fn update_visible_range(&mut self, ctx: &mut BuildContext) {
        if self.items.is_empty() || self.viewport_height <= 0.0 {
            self.first_visible = 0;
            self.last_visible = 0;
            // Early-out when there is nothing to tear down: every layout pass
            // of an empty stack lands here, and the rebuild path has often
            // just torn all rows down (items-changed branch).
            if self.rendered_elements.is_empty() {
                return;
            }
            let (storage, runtime) = self.teardown_conveyance(ctx);
            self.teardown_all_rows(storage.as_ref(), &runtime);
            return;
        }

        // Calculate visible range with some buffer
        let buffer_items = 2; // Render a few extra items above/below

        let first = (self.effective_scroll_offset() / self.item_height) as usize;
        let first = first.saturating_sub(buffer_items);

        let visible_count = (self.viewport_height / self.item_height).ceil() as usize;
        let last = (first + visible_count + buffer_items * 2).min(self.items.len());

        self.first_visible = first;
        self.last_visible = last;

        // Find slots to remove (items no longer visible)
        let slots_to_remove: Vec<_> = self
            .slot_to_item
            .iter()
            .enumerate()
            .filter(|&(_, &item_idx)| item_idx < first || item_idx >= last)
            .map(|(slot, _)| slot)
            .collect();

        // Remove elements in reverse order to maintain valid indices
        if !slots_to_remove.is_empty() {
            let (storage, runtime) = self.teardown_conveyance(ctx);
            let mut removed_rows: Vec<ElementNode> = Vec::with_capacity(slots_to_remove.len());
            for &slot in slots_to_remove.iter().rev() {
                let item_idx = self.slot_to_item[slot];
                self.item_to_slot.remove(&item_idx);
                // Swap-remove to maintain Vec compactness
                let last_slot = self.rendered_elements.len() - 1;
                if slot != last_slot {
                    // Update the mapping for the element we're swapping
                    let swapped_item_idx = self.slot_to_item[last_slot];
                    self.item_to_slot.insert(swapped_item_idx, slot);
                }

                removed_rows.push(self.rendered_elements.swap_remove(slot));
                self.rendered_bounds.swap_remove(slot);
                self.slot_to_item.swap_remove(slot);
            }
            // Deep teardown via the reconciler walk: rows are
            // stack-rooted, and a root-only on_unmount would leave
            // every interactive descendant's observable
            // subscriptions and state slots leaked (single-node
            // hooks deliberately don't recurse — recursion lives in
            // the Reconciler walks). The whole recycle batch goes
            // through one lifecycle session; exact dependency leases make
            // teardown proportional only to the removed rows' live edges.
            Reconciler::unmount_trees_with_cleanup(
                removed_rows.iter_mut().map(|node| node.as_mut()),
                storage.as_ref(),
                &runtime,
            );
        }

        // Build elements that are now visible
        for index in first..last {
            if !self.item_to_slot.contains_key(&index) {
                let item = &self.items[index];
                let view = (self.view_fn)(item);
                let element = view.build(ctx);

                let slot = self.rendered_elements.len();
                let mut node = ElementNode::new(element);
                if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                    // Built while live: the reconciler's mount walk has
                    // already passed, so deep-mount the row subtree now
                    // (tickers, animation subscriptions, pointer
                    // sessions register in on_mount).
                    Reconciler::mount_tree(node.as_mut(), mount_ctx);
                }
                self.rendered_elements.push(node);
                self.rendered_bounds.push(Rect::ZERO); // Will be set in layout
                self.item_to_slot.insert(index, slot);
                self.slot_to_item.push(index);
            }
        }
    }

    /// Reconcile every retained row's view against the CURRENT item
    /// data (audit H1). `rebuild`'s change detection is length-only; on
    /// a same-length item replacement every rendered row stays in
    /// `item_to_slot`, so this in-slot reconcile is the only thing that
    /// refreshes row content. Reconciling — rather than tearing down and
    /// rebuilding — keeps row element identity: state slots,
    /// subscriptions, and in-flight animations survive an item-value
    /// update, and [`Reconciler::reconcile_any`]'s own diffing
    /// (dirty-skip, per-View rebuild) keeps unchanged rows cheap, same
    /// as ForEach's keyed-reuse path. The inherited dirty-skip also
    /// bypasses *changed* prop-fed rows whose dirty-tracked root is
    /// fully clean — the swapped value goes stale (ForEach parity,
    /// pinned by `dirty_tracked_clean_rows_skip_same_length_item_swap`);
    /// observable-driven rows are the blessed pattern for live row
    /// data. REBUILD-path only: `items` can
    /// only change through `View::rebuild`, never through layout.
    ///
    /// Returns the rows' merged [`RebuildOutcome`] so `rebuild` can
    /// propagate the layout request — and so a row-INTERNAL structural
    /// change (type switch deep in a retained row) reaches
    /// `structural_version` instead of decaying to a bool (audit G1
    /// residual).
    fn reconcile_retained_rows(&mut self, ctx: &mut BuildContext) -> RebuildOutcome {
        let mut merged = RebuildOutcome::NoChange;
        for index in self.first_visible..self.last_visible {
            let Some(&slot) = self.item_to_slot.get(&index) else {
                continue;
            };
            let view = (self.view_fn)(&self.items[index]);
            let (row_outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
                &view,
                self.rendered_elements[slot].as_mut(),
                ctx,
            );
            if type_matched {
                merged = merged.merge(row_outcome);
                continue;
            }
            // Type-mismatch replace. Unreachable while `view_fn` returns a
            // single concrete `V` (every row element is `V::Element`), but
            // the reconcile contract demands the branch: build + mount the
            // replacement into the same slot and deep-teardown the old
            // element, exactly like the ForEach / DynView miss paths.
            // Build-before-retire — the deliberate inverse of KeyedList's
            // retire-then-build — because the slot must hold a live
            // ElementNode at every instant; the fresh element swaps in
            // before the old one is torn down.
            let mut fresh = ElementNode::new(view.build(ctx));
            if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                Reconciler::mount_tree(fresh.as_mut(), mount_ctx);
            }
            let mut old = std::mem::replace(&mut self.rendered_elements[slot], fresh);
            let (storage, runtime) = self.teardown_conveyance(ctx);
            Reconciler::unmount_tree_with_cleanup(old.as_mut(), storage.as_ref(), &runtime);
            merged = RebuildOutcome::StructureChanged;
        }
        merged
    }

    /// Storage + runtime conveyance for row teardown, computed once per
    /// teardown batch and handed to
    /// [`Reconciler::unmount_tree_with_cleanup`] /
    /// [`Self::teardown_all_rows`] as a pair, so the two can never
    /// drift apart across call sites (items-changed rebuild, empty
    /// path, recycle loop, and `reconcile_retained_rows`' replace
    /// branch).
    ///
    /// Storage: prefer the calling context's, fall back to the plumbing
    /// captured at build/rebuild. Same stamp-then-`.or(fallback)`
    /// discipline as `RetainedRemovals`.
    ///
    /// Runtime: the calling context's per-window runtime (the rebuild path),
    /// or the runtime retained at mount (the layout path). Framework callers
    /// always provide one of these; direct fixtures must do the same.
    fn teardown_conveyance(
        &self,
        ctx: &BuildContext,
    ) -> (Option<Arc<RwLock<StateStorage>>>, RuntimeContext) {
        let storage = ctx.state_storage().or(self.state_storage.as_ref()).cloned();
        let runtime = ctx
            .runtime_context()
            .cloned()
            .or_else(|| {
                self.mount_ctx
                    .as_ref()
                    .map(|mount| mount.runtime_context().clone())
            })
            .expect("LazyVStack teardown requires a runtime-bearing context");
        (storage, runtime)
    }

    /// Deep-unmount every rendered row via the blessed reconciler walk
    /// ([`Reconciler::unmount_trees_with_cleanup`]: depth-first
    /// `on_unmount` + state-slot drop per node, plus ONE batched
    /// observable unsubscribe for the whole rendered set — audit B8),
    /// then drop all slot bookkeeping. Shared by the empty-items
    /// path and the `items_changed` rebuild branch — anywhere the whole
    /// rendered set is discarded at once.
    fn teardown_all_rows(
        &mut self,
        storage: Option<&Arc<RwLock<StateStorage>>>,
        runtime: &RuntimeContext,
    ) {
        Reconciler::unmount_trees_with_cleanup(
            self.rendered_elements.iter_mut().map(|node| node.as_mut()),
            storage,
            runtime,
        );
        self.rendered_elements.clear();
        self.rendered_bounds.clear();
        self.item_to_slot.clear();
        self.slot_to_item.clear();
    }

    /// Get the current scroll offset.
    #[inline]
    pub fn scroll_offset(&self) -> f32 {
        self.scroll_offset
    }

    /// Set the scroll offset. Cancels any in-flight momentum.
    pub fn set_scroll_offset(&mut self, offset: f32) {
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        let max_scroll =
            (self.items.len() as f32 * self.item_height - self.viewport_height).max(0.0);
        self.scroll_offset = if self.last_layout_bounded_height {
            offset.clamp(0.0, max_scroll)
        } else {
            offset.max(0.0)
        };
    }

    /// Scroll to a specific item index. Cancels any in-flight momentum.
    pub fn scroll_to_index(&mut self, index: usize) {
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        if index < self.items.len() {
            self.scroll_offset = index as f32 * self.item_height;
            if self.last_layout_bounded_height {
                let max_scroll =
                    (self.items.len() as f32 * self.item_height - self.viewport_height).max(0.0);
                self.scroll_offset = self.scroll_offset.min(max_scroll);
            }
        }
    }

    /// Animate the scroll offset to `offset` over `animation`. The target
    /// is clamped to the valid range; no rubber-band overshoot is
    /// synthesised here.
    ///
    /// # Errors
    ///
    /// Returns [`AnimationSpecError::InfiniteAnimationNotAllowed`] for an
    /// animation that cannot settle.
    pub fn set_scroll_offset_animated(
        &mut self,
        offset: f32,
        animation: AnimationSpec,
    ) -> Result<(), AnimationSpecError> {
        let max_scroll =
            (self.items.len() as f32 * self.item_height - self.viewport_height).max(0.0);
        let target = if self.last_layout_bounded_height {
            offset.clamp(0.0, max_scroll)
        } else {
            offset.max(0.0)
        };
        if let Some(animation) =
            animation.resolve_finite(self.current_animation_policy, AnimationChannel::Motion)?
        {
            self.momentum
                .animate_y_to(target, self.scroll_offset, animation);
        } else {
            self.momentum.cancel();
            self.scroll_offset = target;
        }
        self.refresh_momentum_ticker();
        Ok(())
    }

    /// Animate scroll to a specific item index.
    ///
    /// # Errors
    ///
    /// Returns the same finite-animation error as
    /// [`Self::set_scroll_offset_animated`].
    pub fn scroll_to_index_animated(
        &mut self,
        index: usize,
        animation: AnimationSpec,
    ) -> Result<(), AnimationSpecError> {
        if index >= self.items.len() {
            return Ok(());
        }
        let target = (index as f32 * self.item_height).max(0.0);
        self.set_scroll_offset_animated(target, animation)
    }

    /// Apply any pending offset writes from per-axis controllers.
    /// Called at the top of `layout()`. Controller listeners have already
    /// computed the offset values, so this pass only consumes them.
    fn consume_momentum_updates(&mut self) {
        let updates = self.momentum.take_offset_updates();
        if let Some(y) = updates.y {
            self.scroll_offset = y;
        }
        self.refresh_momentum_ticker();
    }

    /// Promote any pending OS-inertia-window decay if its deadline has
    /// passed. Called at the top of `layout()` so a pending fling kicks
    /// in once the wait window elapses.
    fn promote_pending_momentum(&mut self, now: Instant) {
        self.momentum.promote_pending_if_expired(now);
    }

    /// Refresh the attributed-layout ticker so the binding keeps producing
    /// frames while momentum is in flight.
    fn refresh_momentum_ticker(&mut self) {
        let Some(ticker) = self.momentum_ticker.as_mut() else {
            return;
        };
        if self.momentum.is_active() {
            ticker.start();
        } else {
            ticker.stop();
        }
    }

    /// Get the index of the first visible item.
    #[inline]
    pub fn first_visible_index(&self) -> usize {
        self.first_visible
    }

    /// Get the total content height.
    #[inline]
    pub fn content_height(&self) -> f32 {
        self.items.len() as f32 * self.item_height
    }

    /// Whether kinetic momentum decay (or its OS-inertia guard window) is
    /// currently in flight.
    #[inline]
    pub fn is_momentum_active(&self) -> bool {
        self.momentum.is_active()
    }
}

#[cfg(test)]
mod tests;
