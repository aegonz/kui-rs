//! The [`Element`] trait — long-lived, stateful backing for a [`View`](super::View).
//!
//! Elements are created from views and persist across rebuilds. They hold
//! computed layout, render caches, interactive state, and children, and
//! expose narrow opt-in capability traits (`EventHandler`, `Lifecycle`,
//! `Focusable`, ...) via `as_*` accessors.

use crate::input::CursorStyle;
use crate::interaction::ElementId;
use crate::layout::{
    Axis, BoxConstraints, EdgeInsets, FlexItemStyle, Flexibility, LayoutCtx, Point, Rect, Size,
};
use crate::render::RenderContext;
use crate::responsive::StyleContext;

use super::super::dirty::DirtyFlags;
use super::super::lifecycle::ElementNode;
use super::{
    Accessible, CommandProvider, EventHandler, Focusable, LayoutGuide, Lifecycle, OverlayProvider,
};

/// A long-lived, stateful backing for a View.
///
/// Elements are created from Views and persist across rebuilds. They hold:
/// - Computed layout information
/// - Cached render data
/// - Interactive state (hover, focus, etc.)
/// - Child elements
///
/// # Lifecycle
///
/// ```text
/// 1. on_mount()        - Called when element enters the tree
/// 2. layout()          - Compute size from proposal
/// 3. layout_children() - Position children within bounds
/// 4. render()          - Produce render primitives
/// 5. on_event()        - Handle input events
/// 6. on_unmount()      - Called when element leaves the tree
/// ```
pub trait Element: Send + 'static {
    /// Single-pass layout: measure children, compute this element's own size,
    /// position children, and return that size.
    ///
    /// Replaces the old two-phase `layout`(measure) + `layout_children`(arrange)
    /// split. A container lays out each child via
    /// [`LayoutCtx::layout_child`](crate::layout::LayoutCtx::layout_child),
    /// records the child's local position in its own `cached_child_bounds`
    /// (read by render + hit-test), and returns its own size. Leaf elements
    /// ignore `ctx`.
    ///
    /// # Contract
    ///
    /// The returned size MUST satisfy `constraints.constrain(size) == size`
    /// (the layout owner asserts this in debug builds).
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size;

    /// Whether this element's size depends only on the incoming `constraints`,
    /// not on its children (a fixed `Frame`, a `Fill`, a tight box).
    ///
    /// When `true` the element is a relayout boundary: a descendant change
    /// cannot resize it, so layout-dirtiness stops propagating here. Such
    /// elements compute their size via [`compute_size`](Self::compute_size)
    /// without consulting children. Default `false`.
    #[inline]
    fn sized_by_parent(&self) -> bool {
        false
    }

    /// Compute this element's size from `constraints` alone — only consulted
    /// when [`sized_by_parent`](Self::sized_by_parent) is `true`. Default
    /// returns the minimum the constraints allow.
    #[inline]
    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        constraints.constrain(Size::ZERO)
    }

    /// Whether this element must relayout when a descendant relayout boundary
    /// changes internal geometry/state. Most ancestors can stop at the nearest
    /// boundary. Coordinators such as a Table need one parent layout to mirror
    /// a scrolling body's offsets into headers/frozen peers, while in-tree
    /// environment providers must re-enter layout so a descendant boundary is
    /// replayed under the provider's scoped environment.
    #[inline]
    fn observes_descendant_layout(&self) -> bool {
        false
    }

    /// Smallest width this element can take without clipping its content, at
    /// the given height. Part of the intrinsic-sizing protocol (fit-content,
    /// baseline alignment, grid track sizing) that generalizes the former
    /// `intrinsic_size` + `sizing_mode`. Default `0.0`.
    #[inline]
    fn min_intrinsic_width(&self, _height: f32) -> f32 {
        0.0
    }

    /// Largest useful width at the given height (content's natural width).
    /// Default `0.0`.
    #[inline]
    fn max_intrinsic_width(&self, _height: f32) -> f32 {
        0.0
    }

    /// Smallest height this element can take without clipping, at the given
    /// width. Default `0.0`.
    #[inline]
    fn min_intrinsic_height(&self, _width: f32) -> f32 {
        0.0
    }

    /// Largest useful height at the given width. Default `0.0`.
    #[inline]
    fn max_intrinsic_height(&self, _width: f32) -> f32 {
        0.0
    }

    /// Y offset from this element's top to its first typographic baseline,
    /// if any. Used by stack cross-axis alignment when the alignment is
    /// [`VerticalAlignment::FirstTextBaseline`](crate::layout::VerticalAlignment::FirstTextBaseline).
    ///
    /// Returns `None` for elements without text content. The value is in the
    /// element's local coordinate space (0 = top edge). Must be available
    /// after `layout()` has been called — implementers typically cache the
    /// metric from the same measurement pass that produced the size.
    #[inline]
    fn first_baseline(&self) -> Option<f32> {
        None
    }

    /// Y offset from this element's top to its last typographic baseline,
    /// if any. Used by stack cross-axis alignment when the alignment is
    /// [`VerticalAlignment::LastTextBaseline`](crate::layout::VerticalAlignment::LastTextBaseline).
    ///
    /// Returns `None` for elements without text content. Same coordinate
    /// space and lifecycle constraints as [`first_baseline`](Self::first_baseline).
    #[inline]
    fn last_baseline(&self) -> Option<f32> {
        None
    }

    /// Produce render primitives for this element.
    ///
    /// Called during the render pass. The element should emit primitives
    /// to the render context.
    ///
    /// The element renders in LOCAL coordinates - origin is (0, 0) and the
    /// current transform stack handles positioning. Use `size` to know the
    /// available space.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Render context to emit primitives to (transform already set)
    /// * `size` - The element's size (render at local origin 0,0)
    fn render(&self, ctx: &mut RenderContext, size: Size);

    /// Returns an [`EventHandler`] view of this element if it consumes
    /// input events.
    ///
    /// Default returns `None` so non-interactive elements have a single-method
    /// opt-in. Elements that handle events return `Some(self)` and provide an
    /// `EventHandler` impl.
    #[inline]
    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        None
    }

    /// Mutable counterpart of [`as_event_handler`](Self::as_event_handler).
    #[inline]
    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        None
    }

    /// Returns a [`Lifecycle`] view of this element if it observes mount,
    /// unmount, or removal-transition hooks.
    ///
    /// Default returns `None` so non-lifecycle elements have a single-method
    /// opt-in. Elements that need lifecycle callbacks return `Some(self)` and
    /// provide a `Lifecycle` impl.
    #[inline]
    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        None
    }

    /// Mutable counterpart of [`as_lifecycle`](Self::as_lifecycle).
    #[inline]
    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        None
    }

    /// Returns an [`OverlayProvider`] view of this element if it produces
    /// overlay requests or scopes overlay-collection traversal.
    ///
    /// Default returns `None` so non-overlay elements have a single-method
    /// opt-in. Elements that publish overlays return `Some(self)` and provide
    /// an `OverlayProvider` impl.
    #[inline]
    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        None
    }

    /// Mutable counterpart of [`as_overlay_provider`](Self::as_overlay_provider).
    #[inline]
    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        None
    }

    /// Returns a [`CommandProvider`] view of this element if it declares
    /// keyboard commands or defines a scene boundary.
    ///
    /// Default returns `None` so non-command elements have a single-method
    /// opt-in. Elements that participate in command resolution return
    /// `Some(self)` and provide a `CommandProvider` impl.
    #[inline]
    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        None
    }

    /// Mutable counterpart of [`as_command_provider`](Self::as_command_provider).
    #[inline]
    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        None
    }

    /// Get the children of this element for traversal.
    ///
    /// Default implementation returns empty slice (leaf element).
    #[inline]
    fn children(&self) -> &[ElementNode] {
        &[]
    }

    /// Get mutable access to children.
    ///
    /// Default implementation returns empty slice (leaf element).
    #[inline]
    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    /// Returns a [`LayoutGuide`] view of this element if it publishes custom
    /// alignment-guide overrides.
    ///
    /// Default returns `None` so non-overriding elements have a single-method
    /// opt-in. Elements that publish custom guides return `Some(self)` and
    /// provide a `LayoutGuide` impl with their override logic.
    #[inline]
    fn as_layout_guide(&self) -> Option<&dyn LayoutGuide> {
        None
    }

    /// Mutable counterpart of [`as_layout_guide`](Self::as_layout_guide).
    #[inline]
    fn as_layout_guide_mut(&mut self) -> Option<&mut dyn LayoutGuide> {
        None
    }

    /// Returns the element's stable unique ID.
    ///
    /// Every element has an id, minted at construction. The framework uses it
    /// for reactive subscriptions, dirty tracking, hit-testing, focus/hover
    /// capture, and accessibility. Required (no default) so adapters and
    /// wrappers cannot silently drop subscriptions by forgetting an id.
    fn element_id(&self) -> ElementId;

    /// User-supplied [`Key`](crate::component::key::Key) hash attached to
    /// this element, if any. Returned by elements built from a view
    /// wrapped with [`ViewExt::key`](crate::component::modifiers::ViewExt::key)
    /// so the framework — and the test harness — can match against a
    /// stable identity across rebuilds.
    ///
    /// Default returns `None`. Only the keyed-view wrapper overrides
    /// this; production elements do not need to implement it.
    #[inline]
    fn key_hash(&self) -> Option<u64> {
        None
    }

    /// Returns cached bounds for each child (from last layout).
    ///
    /// Used by the container's hit-testing to traverse the element tree.
    /// Layout elements (Stack, ZStack, etc.) should return their cached
    /// child positions. Leaf elements return an empty slice.
    #[inline]
    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    /// Update the cached bounds for a specific child.
    ///
    /// This is used by parent elements that perform custom layout
    /// (like GridLayout) to update child bounds in wrapper elements
    /// (like DynForEach) that wouldn't otherwise know the correct positions.
    ///
    /// Default implementation does nothing. Override in elements that
    /// store child bounds and need external updates.
    #[inline]
    fn set_child_bound(&mut self, _index: usize, _bounds: Rect) {
        // Default: do nothing
    }

    /// Returns a [`Focusable`] view of this element if it participates in focus.
    ///
    /// Default returns `None` so non-focusable elements have a single-method
    /// opt-in to focus semantics. Elements that want focus return `Some(self)`
    /// and provide a `Focusable` impl with their custom behavior.
    ///
    /// Framework callers should not use this directly — use the convenience
    /// methods on [`AnyElement`](super::AnyElement) (`focus_behavior`, `focus_restore_policy`,
    /// `pending_focus_request`, etc.) which delegate through this opt-in.
    #[inline]
    fn as_focusable(&self) -> Option<&dyn Focusable> {
        None
    }

    /// Mutable counterpart of [`as_focusable`](Self::as_focusable).
    #[inline]
    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        None
    }

    /// Returns an [`Accessible`] view of this element if it publishes
    /// accessibility metadata.
    ///
    /// Default returns `None`. Elements that expose semantic structure to
    /// assistive technologies return `Some(self)` and provide an `Accessible`
    /// impl.
    #[inline]
    fn as_accessible(&self) -> Option<&dyn Accessible> {
        None
    }

    /// Mutable counterpart of [`as_accessible`](Self::as_accessible).
    #[inline]
    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        None
    }

    /// Returns true when this element should be a direct pointer hit-test target.
    ///
    /// Every element has a stable ID for accessibility and reconciliation, but
    /// not every element is an interactive target. Passive visual primitives
    /// (e.g. `Text`) should return false so wrappers like `on_tap` receive
    /// clicks on their visual content. Interactive primitives (`Button`,
    /// `TextField`, etc.) override this to return true.
    #[inline]
    fn participates_in_hit_testing(&self) -> bool {
        false
    }

    /// Returns true when this element should receive passive hover enter/leave
    /// events without becoming the interactive pointer target.
    ///
    /// Passive hover hit testing exists for overlay anchors such as tooltips:
    /// hovering the anchor should show the overlay, while clicks, gestures,
    /// focus, and cursor resolution continue to belong to the normal
    /// interactive target under the pointer.
    #[inline]
    fn participates_in_passive_hover_hit_testing(&self) -> bool {
        false
    }

    /// Returns whether passive hover hit testing may traverse this element's
    /// descendants when this element is a semantic boundary.
    ///
    /// Controls such as buttons can remain a single semantic/click/focus target
    /// while still allowing nested tooltip anchors to observe hover.
    #[inline]
    fn allows_passive_hover_descendant_hit_testing(&self) -> bool {
        !self
            .as_accessible()
            .is_some_and(Accessible::is_semantic_boundary)
    }

    /// Returns true when this element should be a pointer-signal target.
    ///
    /// Default: false. Explicit, separate from `participates_in_hit_testing`
    /// because a widget can be a passive drawing surface (no clicks) AND
    /// receive trackpad scroll, or vice versa. Override on any element
    /// that implements [`EventHandler::on_pointer_signal`].
    #[inline]
    fn participates_in_pointer_signals(&self) -> bool {
        false
    }

    /// Whether this element still owns coherent model state for its active
    /// host-managed pointer session.
    ///
    /// The host checks this after every layout. Components whose retained
    /// interaction was invalidated by layout-time source/model changes return
    /// `false`; the host then detaches ownership and delivers one
    /// `ExternalCancel` before another pointer event can route to stale state.
    #[inline]
    fn retains_pointer_session(&self) -> bool {
        true
    }

    /// Returns true if this element blocks scroll (wheel + trackpad) from
    /// reaching elements spatially behind it, even when it does not itself
    /// consume the scroll. Overlay surfaces and modal barriers override this
    /// to `true`. Default: false.
    #[inline]
    fn occludes_pointer_signals(&self) -> bool {
        false
    }

    /// Returns true when this element and its ENTIRE subtree are
    /// transparent to pointer hit testing: the spatial-index walks skip
    /// the subtree, so clicks and hover pass through to whatever is
    /// spatially behind it (audit C-011).
    ///
    /// Distinct from `participates_in_hit_testing() == false`, which
    /// only removes THIS element as a direct target while descendants
    /// remain hittable. `HiddenElement` and `AllowsHitTesting(false)`
    /// override this; `Disabled` deliberately does NOT — a disabled
    /// control still occludes (it swallows clicks rather than letting
    /// them fall through to content behind it, matching SwiftUI/DOM).
    ///
    /// Routing identity is unaffected: the pruned subtree stays in
    /// `id_to_path` so capture / session-holder / focus-restore lookups
    /// keep resolving (same contract as semantic boundaries, audit G4).
    #[inline]
    fn hit_test_transparent(&self) -> bool {
        false
    }

    /// Returns true when this element visually clips its children to
    /// its own laid-out bounds (its `render` wraps child painting in
    /// `push_clip(bounds)`).
    ///
    /// The spatial-index walks use this to clamp every descendant's
    /// hit region to the intersection of its ancestors' clip bounds
    /// (audit C-013): content scrolled or clipped out of view must not
    /// stay clickable or hoverable at its virtual position, where the
    /// pre-order z-order would let it out-rank the visible UI it
    /// spatially lands on. A descendant fully outside the clip is absent from
    /// ordinary hit queries; a partially clipped one is hittable on its
    /// visible part only. Declared rigid-translation children may retain a raw
    /// private candidate for live-verified between-layout scroll routing.
    ///
    /// A `hit_test_margin` never escapes an ancestor clip — clip wins.
    /// The margin exists to make small visible targets easier to hit,
    /// not to make clipped-away space interactive.
    ///
    /// Layout overflow is deliberately NOT affected: children of
    /// non-clipping parents may overflow the parent's rect and remain
    /// hittable there — only containers that visually clip report
    /// `true`. Routing identity is also unaffected: clipped-out
    /// subtrees stay in `id_to_path` (same contract as
    /// [`Self::hit_test_transparent`]).
    #[inline]
    fn clips_content(&self) -> bool {
        false
    }

    /// Index of the child whose subtree may move by a framework-attributed
    /// rigid translation between layout passes.
    ///
    /// The spatial collector retains fully clipped raw candidates only below
    /// this child. That keeps current-position routing sound for offset-only
    /// scrolling without inflating every clipping container's R-tree with
    /// entries that can move only after a normal layout/index rebuild.
    #[doc(hidden)]
    #[inline]
    fn rigid_translation_child_index(&self) -> Option<usize> {
        None
    }

    /// Returns true when gesture delivery INTO this element's subtree
    /// (self included) is blocked for a gesture at `local_pos`, given
    /// the element's laid-out `size` (audit C-011).
    ///
    /// Honored by the container's gesture dispatch (`route_gesture`),
    /// which walks the hit path root → leaf before delivering an
    /// INITIATING gesture (`Tap`, `Press::Started`, `LongPress`,
    /// `Drag::Started`) and, when a wrapper blocks, resumes the bubble
    /// ABOVE the outermost blocking element — handlers outside the
    /// gated subtree keep their normal bubble chance. Terminal and
    /// continuation phases (`Press::Ended`/`Cancelled`, `Drag`
    /// updates/end) always flow so mid-gesture state can clean up.
    ///
    /// The three-phase raw-event channel is gated separately by the
    /// same wrappers' `on_capture` implementations; this hook exists
    /// because the gesture bubble runs inner → outer, so a wrapper's
    /// own handler cannot pre-empt a descendant's.
    #[inline]
    fn blocks_input_delivery(&self, _local_pos: Point, _size: Size) -> bool {
        false
    }

    /// Returns true if this element can receive keyboard focus.
    #[inline]
    fn is_focusable(&self) -> bool {
        self.as_focusable()
            .is_some_and(|f| f.focus_behavior().can_focus())
    }

    /// Returns the flexibility of this element in layout.
    ///
    /// Default is `Fixed` (element uses its natural size).
    /// Override for flexible elements like `Spacer` that expand
    /// to fill available space.
    #[inline]
    fn flexibility(&self) -> Flexibility {
        Flexibility::Fixed
    }

    /// The smallest size this element can sensibly take on the given axis
    /// before it stops being legible or interactive. Returned in logical
    /// pixels; `None` means "no floor — squeeze me freely".
    ///
    /// Consulted by parents that need to allocate less space than the
    /// child's natural size — e.g.
    /// [`StackOverflowBehavior::Shrink`](crate::component::layout::StackOverflowBehavior)
    /// distributes a deficit proportionally across children, but each
    /// child stops shrinking at its floor. Controls (Button, TextField,
    /// icon-button) should override this to advertise a minimum tap
    /// target; layout containers should forward to their primary child.
    ///
    /// Default: `None`.
    #[inline]
    fn min_main_size(&self, _axis: Axis) -> Option<f32> {
        None
    }

    /// Sibling-order paint and hit-test bias.
    ///
    /// Layered parents (currently [`crate::component::layout::ZStack`]) sort
    /// their direct children by this value when scheduling render and event
    /// passes. Higher z paints later (on top) and is hit-tested first.
    /// Default is `0`. Equal values preserve declaration order via stable
    /// sort. Set via the [`crate::component::ViewExt::z_index`] modifier.
    ///
    /// Non-layered parents (VStack, HStack, list-like containers) ignore this
    /// because their children do not overlap geometrically. The override
    /// remains observable through the `AnyElement` trait, but those parents
    /// have no reason to consult it.
    #[inline]
    fn z_index(&self) -> i32 {
        0
    }

    /// Returns CSS-like flex item participation metadata for parent
    /// [`Flex`](crate::component::layout::Flex) containers.
    ///
    /// Unlike legacy [`Flexibility`], this carries grow, shrink, basis, and
    /// min/max constraints in one typed value. Non-flex containers ignore it.
    ///
    /// `ctx` lets responsive flex modifiers resolve their value against the
    /// current container metrics. Static implementations can ignore it.
    #[inline]
    fn flex_item_style(&self, _ctx: &StyleContext) -> Option<FlexItemStyle> {
        None
    }

    /// The minimum hold duration this element wants for the long-press
    /// gesture, if it configures one (audit G3).
    ///
    /// At press start the dispatcher walks the latched gesture path and
    /// applies the deepest `Some` as a per-press override of the
    /// recognizer's `long_press_min_duration`, so
    /// `LongPressable::duration(..)` actually drives the recognizer
    /// instead of being dead config. Default `None`: use the global
    /// recognizer default.
    #[inline]
    fn long_press_duration(&self) -> Option<std::time::Duration> {
        None
    }

    /// Get the element's dirty flags.
    ///
    /// Returns the current dirty state. Default returns clean flags
    /// (for elements that don't support dirty tracking).
    #[inline]
    fn dirty_flags(&self) -> DirtyFlags {
        DirtyFlags::default()
    }

    /// Get mutable access to dirty flags.
    ///
    /// Returns `Some` for elements that support dirty tracking,
    /// `None` for leaf elements that don't need it.
    #[inline]
    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        None
    }

    /// Check if this element or any descendant needs rebuild.
    ///
    /// Used by the reconciler to skip clean subtrees entirely.
    /// Elements with dirty tracking cache descendant state in [`DirtyFlags`],
    /// so this check stays O(1) on clean tracked subtrees.
    #[inline]
    fn any_dirty(&self) -> bool {
        self.dirty_flags().any_rebuild_dirty()
    }

    /// Returns the cursor style this element wants when hovered.
    ///
    /// Return `None` to inherit cursor from parent/default.
    /// Return `Some(style)` to request a specific cursor.
    ///
    /// # Position-Dependent Cursors
    ///
    /// For elements that need different cursors based on mouse position
    /// (e.g., resize handles at edges), override `cursor_style_at()` instead.
    /// The default implementation of `cursor_style_at()` calls this method.
    ///
    /// # Example
    ///
    /// ```ignore
    /// fn cursor_style(&self) -> Option<CursorStyle> {
    ///     if self.is_disabled {
    ///         Some(CursorStyle::NotAllowed)
    ///     } else {
    ///         Some(CursorStyle::Pointer)
    ///     }
    /// }
    /// ```
    #[inline]
    fn cursor_style(&self) -> Option<CursorStyle> {
        None // Default: inherit from parent
    }

    /// Returns the cursor style for a specific position within the element.
    ///
    /// Override this for elements that have different cursor zones, such as
    /// resize handles at edges or corners.
    ///
    /// # Arguments
    ///
    /// * `local_pos` - Mouse position relative to element's origin (0,0 = top-left)
    /// * `bounds` - The element's bounds (for calculating edges/regions)
    ///
    /// # Default Implementation
    ///
    /// Delegates to `cursor_style()`, ignoring position.
    ///
    /// # Example
    ///
    /// ```ignore
    /// fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
    ///     // Check if near edges for resize
    ///     let edge = self.detect_resize_edge(local_pos, bounds);
    ///     if let Some(edge) = edge {
    ///         return Some(edge.to_cursor_style());
    ///     }
    ///     // Fall back to default cursor
    ///     self.cursor_style()
    /// }
    /// ```
    #[inline]
    fn cursor_style_at(&self, _local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        self.cursor_style()
    }

    /// Returns the per-side hit-test margin for this element.
    ///
    /// This margin expands the hit-test area beyond the element's actual bounds.
    /// Used primarily for elements with interactive handles that extend outside
    /// their render bounds (e.g., resize handles on grid items, tab labels with
    /// a wide hit zone on one specific edge, asymmetrically-anchored tooltips).
    ///
    /// **Important:** This does NOT affect layout, rendering, or cached bounds.
    /// It only affects hit-testing in the spatial index and point queries.
    ///
    /// # Returns
    ///
    /// An [`EdgeInsets`] of pixels to expand the hit-test area on each side
    /// independently (left, top, right, bottom). Default is [`EdgeInsets::ZERO`]
    /// (no expansion). For uniform expansion on all four sides, return
    /// `EdgeInsets::all(value)`.
    ///
    /// See ADR-017 for the rationale behind per-side margins (previously a
    /// scalar `f32`).
    ///
    /// # Example
    ///
    /// ```ignore
    /// fn hit_test_margin(&self) -> EdgeInsets {
    ///     if self.edit_mode {
    ///         EdgeInsets::all(self.style.resize_handle_size / 2.0)
    ///     } else {
    ///         EdgeInsets::ZERO
    ///     }
    /// }
    /// ```
    #[inline]
    fn hit_test_margin(&self) -> EdgeInsets {
        EdgeInsets::ZERO
    }

    // =========================================================================
    // Visibility Culling
    // =========================================================================

    /// Render with visibility culling.
    ///
    /// This method checks if the bounds are within the viewport before
    /// rendering. Use this in container elements to skip rendering
    /// children that are offscreen.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Render context with viewport information
    /// * `bounds` - The element's bounds in window coordinates
    ///
    /// Default implementation checks visibility and calls `render()` if visible.
    /// Uses the current transform to convert local bounds to screen space for culling.
    #[inline]
    fn render_culled(&self, ctx: &mut RenderContext, size: Size) {
        // Convert local bounds to screen space using current transform
        let local_bounds = Rect::new(Point::ZERO, size);
        let screen_bounds = ctx.transform_rect(local_bounds);

        if ctx.should_render(screen_bounds) {
            ctx.record_cull(true);
            self.render(ctx, size);
        } else {
            ctx.record_cull(false);
        }
    }

    /// Whether this element wants to expand to fill the parent's resolved
    /// size on the given axis when given a chance.
    ///
    /// `VStack` and `HStack` consult this during their cross-axis fill
    /// pass: after measuring children with `Unconstrained` and discovering
    /// the cross-axis maximum, they re-propose `Exact(max_cross)` to any
    /// child that returns `true` here. This is what makes
    /// `.fill_width()` compose correctly inside
    /// `.fixed_size_horizontal()` (and the symmetric height case): the
    /// container hugs its widest child, and siblings stretch to that width.
    ///
    /// Default: `false`. Override in fill-capable elements (`Frame` with
    /// `FrameSize::Fill`, `Spacer`) and forward in transparent wrappers
    /// (`Padding`, `Background`, `Overlay`, `Clipped`, `ScrollView`).
    #[inline]
    fn wants_fill(&self, _axis: Axis) -> bool {
        false
    }

    /// Whether this element treats a tight (`Exact`) constraint on `axis` as a
    /// *ceiling* rather than a contract — i.e. it deliberately returns its own
    /// intrinsic size (clamped DOWN to the proposed max) instead of stretching
    /// to fill the tight extent.
    ///
    /// This is the SwiftUI-style ceiling-sizing behavior of controls (ADR-027):
    /// a [`Button`](crate::composites::Button) inside an `Exact(_, 44)` frame
    /// stays its natural ~22px tall and centers its own content rather than
    /// growing to 44; a [`TextField`](crate::component::primitives::TextField)
    /// does the same on its *height* axis (but fills on width, where it is
    /// variable-width by design like an `<input>`).
    ///
    /// A parent that wants to *re-arrange a child's content* within a stretched
    /// slot (e.g. [`Frame`](super::super::layout::Frame) centering a
    /// content-hugging `HStack` of text inside a taller `.frame_height`) must
    /// NOT re-propose a tight `Exact` to a ceiling-sizing child: the child would
    /// return its sub-max intrinsic size and trip the owner's
    /// `constrain(returned) == returned` invariant. Querying this lets the
    /// parent skip the re-layout for ceiling controls (whose footprint it still
    /// stretches, and which center their own content) while re-laying-out
    /// genuinely fill-capable containers (`Stack`, `ZStack`, `Padding`-wrapped
    /// stacks) so their content centers within the stretched box.
    ///
    /// Per-axis because the behavior is asymmetric: a `TextField` ceilings on
    /// height but fills on width.
    ///
    /// # Default — single-child transparency
    ///
    /// The default forwards through a *single-child* element to that child, and
    /// reports `false` (fill-capable) for leaf elements and multi-child
    /// containers. This makes the ceiling property propagate automatically
    /// through the many transparent wrappers (`AutoFocus`, `Clickable`,
    /// `Opacity`, an alignment guide, …) without each one re-implementing the
    /// forward — a new wrapper inherits correct behavior for free.
    ///
    /// Overrides are needed only where the default is wrong:
    /// - **Leaf controls** that ceiling-size (`Button`, `TextField`) return
    ///   `true` (per-axis).
    /// - **Layout containers** that genuinely fill a tight constraint
    ///   (`Stack`/`ZStack`) force `false`, since with exactly one child the
    ///   single-child default would otherwise mis-forward the child's ceiling.
    /// - **Multi-child wrappers** sized by a designated child (`Background`,
    ///   `Overlay`, `FrostedSurface`) forward to that content child.
    /// - **Per-axis wrappers** (`Frame`, `FixedSize`, `ScrollView`) implement
    ///   the axis-specific rule (a fixed/scroll axis fills; an unconstrained /
    ///   cross axis is transparent).
    #[inline]
    fn ceilings_axis(&self, axis: Axis) -> bool {
        match self.children() {
            [only] => only.ceilings_axis(axis),
            _ => false,
        }
    }
}
