//! The [`AnyElement`] type-erased trait and its blanket impl over [`Element`].
//!
//! `AnyElement` allows storing heterogeneous element types in the same
//! collection (children slices, the root, retained removal cells, etc.) by
//! flattening every capability — including the `as_*` opt-ins on
//! [`Element`](super::Element) — into directly-callable methods.
//!
//! Framework callers (reconciler, hit-testing, focus, accessibility, layout)
//! interact with elements through this trait. Every concrete `Element`
//! automatically implements it via the blanket impl below; the methods
//! forward straight to the capability traits (`EventHandler`, `Lifecycle`,
//! `Focusable`, `Accessible`, `OverlayProvider`, `CommandProvider`,
//! `LayoutGuide`) so a no-op default never allocates.

use std::any::TypeId;
use std::time::Instant;

use crate::accessibility::{AccessibilityActionRequest, AccessibilityNode};
use crate::animation::Transaction;
use crate::gesture::Gesture;
use crate::input::{Command, CommandBinding, CursorStyle, KeyboardEvent};
use crate::interaction::{ElementId, FocusBehavior, FocusRestorePolicy};
use crate::layout::{
    Axis, BoxConstraints, EdgeInsets, FlexItemStyle, Flexibility, GuideValue, HorizontalAlignment,
    LayoutCtx, Point, Rect, Size, VerticalAlignment,
};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::overlay::OverlayRequest;
use crate::render::RenderContext;
use crate::responsive::StyleContext;
use crate::scene::SceneId;

use super::super::dirty::DirtyFlags;
use super::super::lifecycle::ElementNode;
use super::{
    Accessible, CommandContext, CommandProvider, Element, EventContext, EventInvalidation,
    EventOutcome, Focusable, InputEvent, OverlayProvider, PointerGestureEvent, PointerSignalEvent,
    ScrollReveal,
};

/// Type-erased element for heterogeneous containers.
///
/// This trait is automatically implemented for all `Element` types.
/// It allows storing different element types in the same collection.
pub trait AnyElement: Send + 'static {
    /// Single-pass layout: measure + position children, return own size.
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size;

    /// The concrete element type's name, for the A5 oracle's diffs and
    /// recompute-on-hit panics. Test-only (`incremental-oracle`).
    #[cfg(feature = "incremental-oracle")]
    fn oracle_type_name(&self) -> &'static str {
        "<unnamed element>"
    }

    /// Whether the element's size depends only on constraints (boundary).
    fn sized_by_parent(&self) -> bool;

    /// Compute size from constraints alone (only valid when `sized_by_parent`).
    fn compute_size(&self, constraints: BoxConstraints) -> Size;

    /// Whether this element coordinates descendant relayout boundaries.
    fn observes_descendant_layout(&self) -> bool {
        false
    }

    /// Intrinsic-sizing protocol (fit-content / baseline / grid tracks).
    fn min_intrinsic_width(&self, height: f32) -> f32;
    /// See [`Element::max_intrinsic_width`].
    fn max_intrinsic_width(&self, height: f32) -> f32;
    /// See [`Element::min_intrinsic_height`].
    fn min_intrinsic_height(&self, width: f32) -> f32;
    /// See [`Element::max_intrinsic_height`].
    fn max_intrinsic_height(&self, width: f32) -> f32;

    /// Render the element.
    fn render(&self, ctx: &mut RenderContext, size: Size);

    /// Handle an event (target phase).
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome;

    /// Handle an immediate pointer signal.
    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, bounds: Rect) -> EventOutcome;

    /// Handle a stateful pointer gesture (trackpad pan/zoom lifecycle).
    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, bounds: Rect) -> EventOutcome;

    /// Observe phase-less movement for the topmost passive-hover target,
    /// returning only the resulting invalidation.
    fn on_passive_hover_move(&mut self, position: Point, bounds: Rect) -> EventInvalidation;

    /// Apply default scrolling for an otherwise-unhandled keyboard event.
    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: Instant,
        bounds: Rect,
    ) -> EventOutcome;

    /// Reveal a descendant rectangle inside this scroll container.
    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: Instant,
    ) -> Option<ScrollReveal>;

    /// Handle capture phase.
    fn on_capture(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome;

    /// Handle bubble phase.
    fn on_bubble(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome;

    /// Handle a recognized gesture.
    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome;

    /// Mount callback with context for async operations.
    fn on_mount(&mut self, ctx: &mut MountContext);

    /// Whether this element instance has received its one-shot
    /// `on_mount`. Only the framework lifecycle wrapper
    /// (`ElementNode`'s `LifecycleElement`) tracks mount state; raw
    /// elements report `true` because they carry no one-shot mount
    /// latch to be left behind.
    ///
    /// Consumed by the reconciler's debug-only post-reconcile assertion
    /// that a non-structural frame leaves no unmounted children behind
    /// (audit G6).
    fn is_mounted(&self) -> bool;

    /// Parent-side teardown seam dispatched before descendant unmount hooks.
    fn on_unmounting_descendants(&mut self, ctx: &LifecycleContext);

    /// Unmount callback.
    fn on_unmount(&mut self, ctx: &LifecycleContext);

    /// Start a removal transition if supported.
    fn begin_removal_transition(
        &mut self,
        transaction: Transaction,
        ctx: &LifecycleContext,
    ) -> bool;

    /// Return whether a removal transition has completed.
    fn removal_transition_complete(&self, ctx: &LifecycleContext) -> bool;

    /// Prune completed retained removals from this subtree.
    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool;

    /// Collect declarative overlay requests from this element.
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>);

    /// Whether overlay collection should recurse into descendants.
    fn allows_overlay_descendant_collection(&self) -> bool;

    /// Collect keyboard commands declared by this element.
    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>);

    /// This element's explicit scene scope id, if it starts a scene.
    fn scene_scope_id(&self) -> Option<SceneId>;

    /// This element's explicit scene activation id, if any.
    fn scene_activation_id(&self) -> Option<SceneId>;

    /// Handle a resolved keyboard command.
    fn on_command(&mut self, command: &Command, ctx: &CommandContext, bounds: Rect)
    -> EventOutcome;

    /// Get children.
    fn children(&self) -> &[ElementNode];

    /// Get mutable children.
    fn children_mut(&mut self) -> &mut [ElementNode];

    /// Get the type ID of the concrete element type.
    fn element_type_id(&self) -> TypeId;

    /// Downcast to concrete type.
    fn as_any(&self) -> &dyn std::any::Any;

    /// Downcast to concrete type mutably.
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;

    /// Get a custom horizontal alignment guide override.
    fn horizontal_guide_override(&self, alignment: HorizontalAlignment) -> Option<GuideValue>;

    /// Get a custom vertical alignment guide override.
    fn vertical_guide_override(&self, alignment: VerticalAlignment) -> Option<GuideValue>;

    /// Y offset of this element's first typographic baseline from its top,
    /// if any. See [`Element::first_baseline`].
    fn first_baseline(&self) -> Option<f32>;

    /// Y offset of this element's last typographic baseline from its top,
    /// if any. See [`Element::last_baseline`].
    fn last_baseline(&self) -> Option<f32>;

    /// Get the element's stable unique ID. See [`Element::element_id`].
    fn element_id(&self) -> ElementId;

    /// User-supplied key hash attached to this element, if any. See
    /// [`Element::key_hash`].
    fn key_hash(&self) -> Option<u64>;

    /// Get cached bounds for each child (from last layout).
    fn cached_child_bounds(&self) -> &[Rect];

    /// Update the cached bounds for a specific child.
    fn set_child_bound(&mut self, index: usize, bounds: Rect);

    /// Get this element's focus behavior.
    fn focus_behavior(&self) -> FocusBehavior;

    /// Get this element's temporary focus-restore policy.
    fn focus_restore_policy(&self) -> FocusRestorePolicy;

    /// Whether this element has a pending one-shot automatic focus request.
    fn auto_focus_pending(&self) -> bool;

    /// Clear a pending one-shot automatic focus request.
    fn clear_auto_focus_pending(&mut self);

    /// Pending programmatic focus request the host should apply.
    fn pending_focus_request(&self) -> Option<crate::state::FocusRequest>;

    /// Atomically take the element's pending programmatic focus request
    /// — return it and clear it in one step, so the host applies exactly
    /// the request it drained (audit B9).
    fn take_pending_focus_request(&mut self) -> Option<crate::state::FocusRequest>;

    /// Whether this focused element wants the framework to clear focus
    /// when a press lands outside its bounds (Flutter-style
    /// `onTapOutside`). Default `false`: focus is preserved on press over
    /// non-focusable hits.
    fn wants_outside_press_blur(&self) -> bool;

    /// Whether this element consumes committed text while focused —
    /// drives OS-level IME enablement (see
    /// [`Focusable::accepts_text_input`]).
    fn accepts_text_input(&self) -> bool;

    /// The caret's rectangle in this element's own coordinates, for the
    /// element laid out at `size` (see [`Focusable::ime_cursor_area`]).
    fn ime_cursor_area(&self, size: Size) -> Option<Rect>;

    /// Check if this element can receive keyboard focus.
    fn is_focusable(&self) -> bool;

    /// Get this element's accessibility metadata.
    fn accessibility(&self) -> Option<AccessibilityNode>;

    /// Get virtual accessibility-only children. `bounds` is the element's
    /// most recently laid-out absolute bounds, so implementers that
    /// publish per-child geometry can attach absolute bounds.
    fn accessibility_virtual_children(&self, bounds: Rect) -> Vec<AccessibilityNode>;

    /// Whether semantic traversals should stop at this element.
    fn is_semantic_boundary(&self) -> bool;

    /// Whether the child at `index` is omitted from the accessibility tree
    /// only (see [`Accessible::accessibility_child_hidden`]).
    fn accessibility_child_hidden(&self, index: usize) -> bool;

    /// Perform a resolved assistive-technology action (see
    /// [`Accessible::perform_accessibility_action`]).
    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome;

    /// Whether this element should be a direct pointer hit-test target.
    fn participates_in_hit_testing(&self) -> bool;

    /// Whether this element should be a passive hover hit-test target.
    fn participates_in_passive_hover_hit_testing(&self) -> bool;

    /// Whether passive hover hit testing may inspect descendants through this element.
    fn allows_passive_hover_descendant_hit_testing(&self) -> bool;

    /// Whether this element should be a pointer-signal target.
    fn participates_in_pointer_signals(&self) -> bool;

    /// Whether retained state still validates this element's active pointer session.
    fn retains_pointer_session(&self) -> bool;

    /// Whether this element blocks scroll from reaching elements behind it.
    fn occludes_pointer_signals(&self) -> bool;

    /// Whether this element's entire subtree is transparent to pointer
    /// hit testing. See [`Element::hit_test_transparent`] (audit C-011).
    fn hit_test_transparent(&self) -> bool;

    /// Whether this element visually clips its children to its own
    /// bounds. See [`Element::clips_content`] (audit C-013).
    fn clips_content(&self) -> bool;

    /// Child subtree eligible for framework-attributed rigid translation.
    fn rigid_translation_child_index(&self) -> Option<usize>;

    /// Whether gesture delivery into this element's subtree is blocked
    /// at `local_pos`. See [`Element::blocks_input_delivery`]
    /// (audit C-011).
    fn blocks_input_delivery(&self, local_pos: Point, size: Size) -> bool;

    /// Get the flexibility of this element.
    fn flexibility(&self) -> Flexibility;

    /// Smallest sensible main-axis size for this element. See
    /// [`Element::min_main_size`].
    fn min_main_size(&self, axis: Axis) -> Option<f32>;

    /// Sibling-order paint and hit-test bias. See [`Element::z_index`].
    fn z_index(&self) -> i32;

    /// Get this element's flex item style, if any.
    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle>;

    /// The element's configured long-press hold duration, if any. See
    /// [`Element::long_press_duration`] (audit G3).
    fn long_press_duration(&self) -> Option<std::time::Duration>;

    /// Get the element's dirty flags.
    fn dirty_flags(&self) -> DirtyFlags;

    /// Get mutable access to dirty flags.
    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags>;

    /// Check if this element or any descendant needs rebuild.
    fn any_dirty(&self) -> bool;

    /// Returns the cursor style this element wants when hovered.
    fn cursor_style(&self) -> Option<CursorStyle>;

    /// Returns the cursor style for a specific position within the element.
    fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle>;

    /// Returns the per-side hit-test margin for this element.
    ///
    /// See [`Element::hit_test_margin`] and ADR-017.
    fn hit_test_margin(&self) -> EdgeInsets;

    /// Render with visibility culling.
    fn render_culled(&self, ctx: &mut RenderContext, size: Size);

    /// Whether this element wants to fill the parent's resolved cross-axis
    /// size during a stack's cross-axis fill pass. See [`Element::wants_fill`].
    fn wants_fill(&self, axis: Axis) -> bool;

    /// Whether a tight constraint on `axis` is a ceiling, not a contract.
    /// See [`Element::ceilings_axis`].
    fn ceilings_axis(&self, axis: Axis) -> bool;
}

impl<E: Element + 'static> AnyElement for E {
    #[inline]
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_layout_run();
        Element::layout(self, constraints, ctx)
    }

    #[cfg(feature = "incremental-oracle")]
    fn oracle_type_name(&self) -> &'static str {
        std::any::type_name::<E>()
    }

    #[inline]
    fn sized_by_parent(&self) -> bool {
        Element::sized_by_parent(self)
    }

    #[inline]
    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        Element::compute_size(self, constraints)
    }

    #[inline]
    fn observes_descendant_layout(&self) -> bool {
        Element::observes_descendant_layout(self)
    }

    #[inline]
    fn min_intrinsic_width(&self, height: f32) -> f32 {
        Element::min_intrinsic_width(self, height)
    }

    #[inline]
    fn max_intrinsic_width(&self, height: f32) -> f32 {
        Element::max_intrinsic_width(self, height)
    }

    #[inline]
    fn min_intrinsic_height(&self, width: f32) -> f32 {
        Element::min_intrinsic_height(self, width)
    }

    #[inline]
    fn max_intrinsic_height(&self, width: f32) -> f32 {
        Element::max_intrinsic_height(self, width)
    }

    #[inline]
    fn render(&self, ctx: &mut RenderContext, size: Size) {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_render_visit();
        Element::render(self, ctx, size)
    }

    #[inline]
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .map_or_else(EventOutcome::ignored, |h| h.on_event(event, ctx, bounds))
            .with_layout_source(source)
    }

    #[inline]
    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, bounds: Rect) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .map_or_else(EventOutcome::ignored, |h| {
                h.on_pointer_signal(event, bounds)
            })
            .with_layout_source(source)
    }

    #[inline]
    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, bounds: Rect) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .map_or_else(EventOutcome::ignored, |h| {
                h.on_pointer_gesture(event, bounds)
            })
            .with_layout_source(source)
    }

    #[inline]
    fn on_passive_hover_move(&mut self, position: Point, bounds: Rect) -> EventInvalidation {
        Element::as_event_handler_mut(self).map_or(EventInvalidation::NONE, |handler| {
            handler.on_passive_hover_move(position, bounds)
        })
    }

    #[inline]
    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: Instant,
        bounds: Rect,
    ) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .map_or_else(EventOutcome::ignored, |h| {
                h.on_scroll_key(event, timestamp, bounds)
            })
            .with_layout_source(source)
    }

    #[inline]
    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: Instant,
    ) -> Option<ScrollReveal> {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .and_then(|h| h.scroll_rect_into_view(target_bounds, viewport_bounds, timestamp))
            .map(|mut reveal| {
                reveal.outcome = reveal.outcome.with_layout_source(source);
                reveal
            })
    }

    #[inline]
    fn on_capture(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .map_or_else(EventOutcome::ignored, |h| h.on_capture(event, ctx, bounds))
            .with_layout_source(source)
    }

    #[inline]
    fn on_bubble(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .map_or_else(EventOutcome::ignored, |h| h.on_bubble(event, ctx, bounds))
            .with_layout_source(source)
    }

    #[inline]
    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_event_handler_mut(self)
            .map_or_else(EventOutcome::ignored, |h| {
                h.on_gesture(gesture, ctx, bounds)
            })
            .with_layout_source(source)
    }

    #[inline]
    fn on_mount(&mut self, ctx: &mut MountContext) {
        if let Some(l) = Element::as_lifecycle_mut(self) {
            l.on_mount(ctx);
        }
    }

    #[inline]
    fn is_mounted(&self) -> bool {
        // Raw elements have no one-shot mount latch; only the
        // `LifecycleElement` wrapper overrides this with real state.
        true
    }

    #[inline]
    fn on_unmounting_descendants(&mut self, ctx: &LifecycleContext) {
        if let Some(l) = Element::as_lifecycle_mut(self) {
            l.on_unmounting_descendants(ctx);
        }
    }

    #[inline]
    fn on_unmount(&mut self, ctx: &LifecycleContext) {
        if let Some(l) = Element::as_lifecycle_mut(self) {
            l.on_unmount(ctx);
        }
    }

    #[inline]
    fn begin_removal_transition(
        &mut self,
        transaction: Transaction,
        ctx: &LifecycleContext,
    ) -> bool {
        Element::as_lifecycle_mut(self)
            .is_some_and(|l| l.begin_removal_transition(transaction, ctx))
    }

    #[inline]
    fn removal_transition_complete(&self, ctx: &LifecycleContext) -> bool {
        Element::as_lifecycle(self).is_none_or(|l| l.removal_transition_complete(ctx))
    }

    #[inline]
    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        // A node's Lifecycle hook owns only retained children that are not
        // exposed through `children_mut()`. The framework always traverses
        // the regular subtree, including when the node also has local
        // lifecycle resources of its own.
        let mut pruned = Element::as_lifecycle_mut(self)
            .is_some_and(|lifecycle| lifecycle.prune_completed_removals(ctx));
        for child in Element::children_mut(self) {
            pruned |= child.prune_completed_removals(ctx);
        }
        pruned
    }

    #[inline]
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        if let Some(p) = Element::as_overlay_provider(self) {
            p.collect_overlay_requests(requests);
        }
    }

    #[inline]
    fn allows_overlay_descendant_collection(&self) -> bool {
        Element::as_overlay_provider(self)
            .is_none_or(OverlayProvider::allows_overlay_descendant_collection)
    }

    #[inline]
    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>) {
        if let Some(p) = Element::as_command_provider(self) {
            p.collect_keyboard_commands(commands);
        }
    }

    #[inline]
    fn scene_scope_id(&self) -> Option<SceneId> {
        Element::as_command_provider(self).and_then(CommandProvider::scene_scope_id)
    }

    #[inline]
    fn scene_activation_id(&self) -> Option<SceneId> {
        Element::as_command_provider(self).and_then(CommandProvider::scene_activation_id)
    }

    #[inline]
    fn on_command(
        &mut self,
        command: &Command,
        ctx: &CommandContext,
        bounds: Rect,
    ) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_command_provider_mut(self)
            .map_or_else(EventOutcome::ignored, |p| {
                p.on_command(command, ctx, bounds)
            })
            .with_layout_source(source)
    }

    #[inline]
    fn children(&self) -> &[ElementNode] {
        Element::children(self)
    }

    #[inline]
    fn children_mut(&mut self) -> &mut [ElementNode] {
        Element::children_mut(self)
    }

    #[inline]
    fn element_type_id(&self) -> TypeId {
        TypeId::of::<E>()
    }

    #[inline]
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    #[inline]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    #[inline]
    fn horizontal_guide_override(&self, alignment: HorizontalAlignment) -> Option<GuideValue> {
        Element::as_layout_guide(self).and_then(|g| g.horizontal_guide_override(alignment))
    }

    #[inline]
    fn vertical_guide_override(&self, alignment: VerticalAlignment) -> Option<GuideValue> {
        Element::as_layout_guide(self).and_then(|g| g.vertical_guide_override(alignment))
    }

    #[inline]
    fn first_baseline(&self) -> Option<f32> {
        Element::first_baseline(self)
    }

    #[inline]
    fn last_baseline(&self) -> Option<f32> {
        Element::last_baseline(self)
    }

    #[inline]
    fn element_id(&self) -> ElementId {
        Element::element_id(self)
    }

    #[inline]
    fn key_hash(&self) -> Option<u64> {
        Element::key_hash(self)
    }

    #[inline]
    fn cached_child_bounds(&self) -> &[Rect] {
        Element::cached_child_bounds(self)
    }

    #[inline]
    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        Element::set_child_bound(self, index, bounds)
    }

    #[inline]
    fn focus_behavior(&self) -> FocusBehavior {
        Element::as_focusable(self).map_or_else(FocusBehavior::none, Focusable::focus_behavior)
    }

    #[inline]
    fn focus_restore_policy(&self) -> FocusRestorePolicy {
        Element::as_focusable(self)
            .map_or(FocusRestorePolicy::Clear, Focusable::focus_restore_policy)
    }

    #[inline]
    fn auto_focus_pending(&self) -> bool {
        Element::as_focusable(self).is_some_and(Focusable::auto_focus_pending)
    }

    #[inline]
    fn clear_auto_focus_pending(&mut self) {
        if let Some(f) = Element::as_focusable_mut(self) {
            f.clear_auto_focus_pending();
        }
    }

    #[inline]
    fn pending_focus_request(&self) -> Option<crate::state::FocusRequest> {
        Element::as_focusable(self).and_then(Focusable::pending_focus_request)
    }

    #[inline]
    fn take_pending_focus_request(&mut self) -> Option<crate::state::FocusRequest> {
        Element::as_focusable_mut(self).and_then(|f| f.take_pending_focus_request())
    }

    #[inline]
    fn wants_outside_press_blur(&self) -> bool {
        Element::as_focusable(self).is_some_and(Focusable::wants_outside_press_blur)
    }

    #[inline]
    fn accepts_text_input(&self) -> bool {
        Element::as_focusable(self).is_some_and(Focusable::accepts_text_input)
    }

    #[inline]
    fn ime_cursor_area(&self, size: Size) -> Option<Rect> {
        Element::as_focusable(self).and_then(|focusable| focusable.ime_cursor_area(size))
    }

    #[inline]
    fn is_focusable(&self) -> bool {
        Element::is_focusable(self)
    }

    #[inline]
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Element::as_accessible(self).and_then(Accessible::accessibility)
    }

    #[inline]
    fn accessibility_virtual_children(&self, bounds: Rect) -> Vec<AccessibilityNode> {
        Element::as_accessible(self)
            .map(|a| Accessible::accessibility_virtual_children(a, bounds))
            .unwrap_or_default()
    }

    #[inline]
    fn is_semantic_boundary(&self) -> bool {
        Element::as_accessible(self).is_some_and(Accessible::is_semantic_boundary)
    }

    #[inline]
    fn accessibility_child_hidden(&self, index: usize) -> bool {
        Element::as_accessible(self).is_some_and(|a| a.accessibility_child_hidden(index))
    }

    #[inline]
    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        let source = Element::element_id(self);
        Element::as_accessible_mut(self)
            .map_or_else(EventOutcome::ignored, |a| {
                a.perform_accessibility_action(request)
            })
            .with_layout_source(source)
    }

    #[inline]
    fn participates_in_hit_testing(&self) -> bool {
        Element::participates_in_hit_testing(self)
    }

    #[inline]
    fn participates_in_passive_hover_hit_testing(&self) -> bool {
        Element::participates_in_passive_hover_hit_testing(self)
    }

    #[inline]
    fn allows_passive_hover_descendant_hit_testing(&self) -> bool {
        Element::allows_passive_hover_descendant_hit_testing(self)
    }

    #[inline]
    fn participates_in_pointer_signals(&self) -> bool {
        Element::participates_in_pointer_signals(self)
    }

    #[inline]
    fn retains_pointer_session(&self) -> bool {
        Element::retains_pointer_session(self)
    }

    #[inline]
    fn occludes_pointer_signals(&self) -> bool {
        Element::occludes_pointer_signals(self)
    }

    #[inline]
    fn hit_test_transparent(&self) -> bool {
        Element::hit_test_transparent(self)
    }

    #[inline]
    fn clips_content(&self) -> bool {
        Element::clips_content(self)
    }

    #[inline]
    fn rigid_translation_child_index(&self) -> Option<usize> {
        Element::rigid_translation_child_index(self)
    }

    #[inline]
    fn blocks_input_delivery(&self, local_pos: Point, size: Size) -> bool {
        Element::blocks_input_delivery(self, local_pos, size)
    }

    #[inline]
    fn flexibility(&self) -> Flexibility {
        Element::flexibility(self)
    }

    #[inline]
    fn min_main_size(&self, axis: Axis) -> Option<f32> {
        Element::min_main_size(self, axis)
    }

    #[inline]
    fn z_index(&self) -> i32 {
        Element::z_index(self)
    }

    #[inline]
    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        Element::flex_item_style(self, ctx)
    }

    #[inline]
    fn long_press_duration(&self) -> Option<std::time::Duration> {
        Element::long_press_duration(self)
    }

    #[inline]
    fn dirty_flags(&self) -> DirtyFlags {
        Element::dirty_flags(self)
    }

    #[inline]
    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Element::dirty_flags_mut(self)
    }

    #[inline]
    fn any_dirty(&self) -> bool {
        Element::any_dirty(self)
    }

    #[inline]
    fn cursor_style(&self) -> Option<CursorStyle> {
        Element::cursor_style(self)
    }

    #[inline]
    fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
        Element::cursor_style_at(self, local_pos, bounds)
    }

    #[inline]
    fn hit_test_margin(&self) -> EdgeInsets {
        Element::hit_test_margin(self)
    }

    #[inline]
    fn render_culled(&self, ctx: &mut RenderContext, size: Size) {
        Element::render_culled(self, ctx, size)
    }

    #[inline]
    fn wants_fill(&self, axis: Axis) -> bool {
        Element::wants_fill(self, axis)
    }

    #[inline]
    fn ceilings_axis(&self, axis: Axis) -> bool {
        Element::ceilings_axis(self, axis)
    }
}
