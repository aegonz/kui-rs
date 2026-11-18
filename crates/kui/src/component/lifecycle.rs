//! Element lifecycle ownership.

use std::any::{Any, TypeId};
use std::ops::{Deref, DerefMut};
use std::time::Instant;

use crate::accessibility::AccessibilityNode;
use crate::animation::Transaction;
use crate::component::BuildContext;
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    AnyElement, CommandContext, Element, EventContext, EventOutcome, InputEvent,
    PointerGestureEvent, PointerSignalEvent, ScrollReveal,
};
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

/// A framework-managed element node.
///
/// `ElementNode` is the normal storage type for child elements. It keeps raw
/// trait-object boxing behind the framework lifecycle wrapper, so elements
/// inserted into KUI-owned trees consistently get one-shot mount/unmount
/// semantics without component authors manually tracking a mounted flag.
pub struct ElementNode {
    inner: Box<dyn AnyElement>,
}

impl ElementNode {
    /// Create a managed node from a concrete element.
    ///
    /// This is the escape hatch for custom elements that are not produced by a
    /// `View` during this build pass. Prefer [`AnyView::build_any`] when a
    /// view is available.
    pub fn new<E>(element: E) -> Self
    where
        E: Element + 'static,
    {
        Self {
            inner: Box::new(LifecycleElement {
                inner: element,
                mounted: false,
            }),
        }
    }

    /// Build a view into a managed element node.
    pub(crate) fn from_view<V>(view: &V, ctx: &mut BuildContext<'_>) -> Self
    where
        V: crate::component::View,
    {
        Self::new(view.build(ctx))
    }

    /// Borrow the wrapped element.
    #[inline]
    pub fn as_element(&self) -> &dyn AnyElement {
        self.inner.as_ref()
    }

    /// Mutably borrow the wrapped element.
    #[inline]
    pub fn as_element_mut(&mut self) -> &mut dyn AnyElement {
        self.inner.as_mut()
    }
}

impl AsRef<dyn AnyElement> for ElementNode {
    #[inline]
    fn as_ref(&self) -> &dyn AnyElement {
        self.as_element()
    }
}

impl AsMut<dyn AnyElement> for ElementNode {
    #[inline]
    fn as_mut(&mut self) -> &mut dyn AnyElement {
        self.as_element_mut()
    }
}

impl Deref for ElementNode {
    type Target = dyn AnyElement;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_element()
    }
}

impl DerefMut for ElementNode {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_element_mut()
    }
}

/// An owned element tree root.
///
/// Use this for standalone roots such as a reconciler root. Child ownership
/// should use [`ElementNode`] through `Element::children`.
pub struct ElementTree {
    root: ElementNode,
}

impl ElementTree {
    pub(crate) fn new(root: ElementNode) -> Self {
        Self { root }
    }

    /// Borrow the tree root.
    #[inline]
    pub fn root(&self) -> &dyn AnyElement {
        self.root.as_ref()
    }

    /// Mutably borrow the tree root.
    #[inline]
    pub fn root_mut(&mut self) -> &mut dyn AnyElement {
        self.root.as_mut()
    }

    pub(crate) fn root_node_mut(&mut self) -> &mut ElementNode {
        &mut self.root
    }
}

struct LifecycleElement<E> {
    inner: E,
    mounted: bool,
}

impl<E> AnyElement for LifecycleElement<E>
where
    E: Element + 'static,
{
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // The owner (LayoutCtx::layout_child) handles caching keyed on this
        // element's id + constraints, so LifecycleElement just delegates —
        // the per-element memo (LayoutCache/content_version) is gone.
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_layout_run();
        Element::layout(&mut self.inner, constraints, ctx)
    }

    #[cfg(feature = "incremental-oracle")]
    fn oracle_type_name(&self) -> &'static str {
        std::any::type_name::<E>()
    }

    fn sized_by_parent(&self) -> bool {
        Element::sized_by_parent(&self.inner)
    }

    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        Element::compute_size(&self.inner, constraints)
    }

    fn observes_descendant_layout(&self) -> bool {
        Element::observes_descendant_layout(&self.inner)
    }

    fn min_intrinsic_width(&self, height: f32) -> f32 {
        Element::min_intrinsic_width(&self.inner, height)
    }

    fn max_intrinsic_width(&self, height: f32) -> f32 {
        Element::max_intrinsic_width(&self.inner, height)
    }

    fn min_intrinsic_height(&self, width: f32) -> f32 {
        Element::min_intrinsic_height(&self.inner, width)
    }

    fn max_intrinsic_height(&self, width: f32) -> f32 {
        Element::max_intrinsic_height(&self.inner, width)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_render_visit();
        let element_id = Element::element_id(&self.inner);
        ctx.with_element_scope(element_id, |ctx| Element::render(&self.inner, ctx, size));
    }

    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        AnyElement::on_event(&mut self.inner, event, ctx, bounds)
    }

    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, bounds: Rect) -> EventOutcome {
        AnyElement::on_pointer_signal(&mut self.inner, event, bounds)
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, bounds: Rect) -> EventOutcome {
        AnyElement::on_pointer_gesture(&mut self.inner, event, bounds)
    }

    fn on_passive_hover_move(
        &mut self,
        position: Point,
        bounds: Rect,
    ) -> crate::component::EventInvalidation {
        AnyElement::on_passive_hover_move(&mut self.inner, position, bounds)
    }

    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: Instant,
        bounds: Rect,
    ) -> EventOutcome {
        AnyElement::on_scroll_key(&mut self.inner, event, timestamp, bounds)
    }

    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: Instant,
    ) -> Option<ScrollReveal> {
        AnyElement::scroll_rect_into_view(
            &mut self.inner,
            target_bounds,
            viewport_bounds,
            timestamp,
        )
    }

    fn on_capture(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        AnyElement::on_capture(&mut self.inner, event, ctx, bounds)
    }

    fn on_bubble(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        AnyElement::on_bubble(&mut self.inner, event, ctx, bounds)
    }

    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        AnyElement::on_gesture(&mut self.inner, gesture, ctx, bounds)
    }

    fn on_mount(&mut self, ctx: &mut MountContext) {
        // Overlay providers register on EVERY mount walk that visits
        // them, BEFORE the mounted guard (audit C-019): the insert is
        // idempotent, and re-registering an already-mounted element
        // keeps a provider live in the registry when a previously
        // mounted subtree is walked again (e.g. `Reconciler::mount_tree`
        // covering the whole tree after a structural reconcile). The
        // registry has no unmount hook — dead ids are pruned by the
        // container when they stop resolving through `id_to_path`.
        if Element::as_overlay_provider(&self.inner).is_some()
            && let Some(providers) = ctx.overlay_providers()
        {
            providers.register(Element::element_id(&self.inner));
        }
        if self.mounted {
            return;
        }
        self.mounted = true;
        AnyElement::on_mount(&mut self.inner, ctx);
    }

    fn is_mounted(&self) -> bool {
        self.mounted
    }

    fn on_unmounting_descendants(&mut self, ctx: &LifecycleContext) {
        if self.mounted {
            AnyElement::on_unmounting_descendants(&mut self.inner, ctx);
        }
    }

    fn on_unmount(&mut self, ctx: &LifecycleContext) {
        if !self.mounted {
            return;
        }
        self.mounted = false;
        AnyElement::on_unmount(&mut self.inner, ctx);
    }

    fn begin_removal_transition(
        &mut self,
        transaction: Transaction,
        ctx: &LifecycleContext,
    ) -> bool {
        AnyElement::begin_removal_transition(&mut self.inner, transaction, ctx)
    }

    fn removal_transition_complete(&self, ctx: &LifecycleContext) -> bool {
        AnyElement::removal_transition_complete(&self.inner, ctx)
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        AnyElement::prune_completed_removals(&mut self.inner, ctx)
    }

    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        AnyElement::collect_overlay_requests(&self.inner, requests);
    }

    fn allows_overlay_descendant_collection(&self) -> bool {
        AnyElement::allows_overlay_descendant_collection(&self.inner)
    }

    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>) {
        AnyElement::collect_keyboard_commands(&self.inner, commands);
    }

    fn scene_scope_id(&self) -> Option<crate::scene::SceneId> {
        AnyElement::scene_scope_id(&self.inner)
    }

    fn scene_activation_id(&self) -> Option<crate::scene::SceneId> {
        AnyElement::scene_activation_id(&self.inner)
    }

    fn on_command(
        &mut self,
        command: &Command,
        ctx: &CommandContext,
        bounds: Rect,
    ) -> EventOutcome {
        AnyElement::on_command(&mut self.inner, command, ctx, bounds)
    }

    fn children(&self) -> &[ElementNode] {
        Element::children(&self.inner)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        Element::children_mut(&mut self.inner)
    }

    fn element_type_id(&self) -> TypeId {
        TypeId::of::<E>()
    }

    fn as_any(&self) -> &dyn Any {
        &self.inner
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        &mut self.inner
    }

    fn horizontal_guide_override(&self, alignment: HorizontalAlignment) -> Option<GuideValue> {
        AnyElement::horizontal_guide_override(&self.inner, alignment)
    }

    fn vertical_guide_override(&self, alignment: VerticalAlignment) -> Option<GuideValue> {
        AnyElement::vertical_guide_override(&self.inner, alignment)
    }

    fn first_baseline(&self) -> Option<f32> {
        AnyElement::first_baseline(&self.inner)
    }

    fn last_baseline(&self) -> Option<f32> {
        AnyElement::last_baseline(&self.inner)
    }

    fn element_id(&self) -> ElementId {
        Element::element_id(&self.inner)
    }

    fn key_hash(&self) -> Option<u64> {
        Element::key_hash(&self.inner)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        Element::cached_child_bounds(&self.inner)
    }

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        Element::set_child_bound(&mut self.inner, index, bounds);
    }

    fn focus_behavior(&self) -> FocusBehavior {
        AnyElement::focus_behavior(&self.inner)
    }

    fn focus_restore_policy(&self) -> FocusRestorePolicy {
        AnyElement::focus_restore_policy(&self.inner)
    }

    fn auto_focus_pending(&self) -> bool {
        AnyElement::auto_focus_pending(&self.inner)
    }

    fn clear_auto_focus_pending(&mut self) {
        AnyElement::clear_auto_focus_pending(&mut self.inner);
    }

    fn pending_focus_request(&self) -> Option<crate::state::FocusRequest> {
        AnyElement::pending_focus_request(&self.inner)
    }

    fn take_pending_focus_request(&mut self) -> Option<crate::state::FocusRequest> {
        AnyElement::take_pending_focus_request(&mut self.inner)
    }

    fn wants_outside_press_blur(&self) -> bool {
        AnyElement::wants_outside_press_blur(&self.inner)
    }

    fn accepts_text_input(&self) -> bool {
        AnyElement::accepts_text_input(&self.inner)
    }

    fn ime_cursor_area(&self, size: Size) -> Option<Rect> {
        AnyElement::ime_cursor_area(&self.inner, size)
    }

    fn is_focusable(&self) -> bool {
        Element::is_focusable(&self.inner)
    }

    fn accessibility(&self) -> Option<AccessibilityNode> {
        AnyElement::accessibility(&self.inner)
    }

    fn accessibility_virtual_children(&self, bounds: Rect) -> Vec<AccessibilityNode> {
        AnyElement::accessibility_virtual_children(&self.inner, bounds)
    }

    fn is_semantic_boundary(&self) -> bool {
        AnyElement::is_semantic_boundary(&self.inner)
    }

    fn accessibility_child_hidden(&self, index: usize) -> bool {
        AnyElement::accessibility_child_hidden(&self.inner, index)
    }

    fn perform_accessibility_action(
        &mut self,
        request: &crate::accessibility::AccessibilityActionRequest,
    ) -> EventOutcome {
        AnyElement::perform_accessibility_action(&mut self.inner, request)
    }

    fn participates_in_hit_testing(&self) -> bool {
        Element::participates_in_hit_testing(&self.inner)
    }

    fn participates_in_passive_hover_hit_testing(&self) -> bool {
        Element::participates_in_passive_hover_hit_testing(&self.inner)
    }

    fn allows_passive_hover_descendant_hit_testing(&self) -> bool {
        Element::allows_passive_hover_descendant_hit_testing(&self.inner)
    }

    fn participates_in_pointer_signals(&self) -> bool {
        Element::participates_in_pointer_signals(&self.inner)
    }

    fn retains_pointer_session(&self) -> bool {
        Element::retains_pointer_session(&self.inner)
    }

    fn occludes_pointer_signals(&self) -> bool {
        Element::occludes_pointer_signals(&self.inner)
    }

    fn hit_test_transparent(&self) -> bool {
        Element::hit_test_transparent(&self.inner)
    }

    fn clips_content(&self) -> bool {
        Element::clips_content(&self.inner)
    }

    fn rigid_translation_child_index(&self) -> Option<usize> {
        Element::rigid_translation_child_index(&self.inner)
    }

    fn blocks_input_delivery(&self, local_pos: Point, size: Size) -> bool {
        Element::blocks_input_delivery(&self.inner, local_pos, size)
    }

    fn flexibility(&self) -> Flexibility {
        Element::flexibility(&self.inner)
    }

    fn min_main_size(&self, axis: Axis) -> Option<f32> {
        Element::min_main_size(&self.inner, axis)
    }

    fn z_index(&self) -> i32 {
        Element::z_index(&self.inner)
    }

    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        Element::flex_item_style(&self.inner, ctx)
    }

    fn long_press_duration(&self) -> Option<std::time::Duration> {
        Element::long_press_duration(&self.inner)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        Element::dirty_flags(&self.inner)
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Element::dirty_flags_mut(&mut self.inner)
    }

    fn any_dirty(&self) -> bool {
        Element::any_dirty(&self.inner)
    }

    fn cursor_style(&self) -> Option<CursorStyle> {
        Element::cursor_style(&self.inner)
    }

    fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
        Element::cursor_style_at(&self.inner, local_pos, bounds)
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        Element::hit_test_margin(&self.inner)
    }

    fn render_culled(&self, ctx: &mut RenderContext, size: Size) {
        Element::render_culled(&self.inner, ctx, size);
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        Element::wants_fill(&self.inner, axis)
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        Element::ceilings_axis(&self.inner, axis)
    }
}
