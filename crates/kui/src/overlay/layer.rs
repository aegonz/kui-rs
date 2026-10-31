//! Top-level overlay layer element.
//!
//! `OverlayLayerElement` owns every active overlay's element subtree and
//! lifecycle metadata. It sits at the reconciler root inside
//! [`OverlayHostElement`](super::host::OverlayHostElement), so the
//! unified spatial index, render walk, layout walk, and dirty-marking pass all
//! reach overlay subtrees naturally. AccessKit publication is the deliberate
//! exception: laid-out entries are projected once through the container's
//! overlay-specific accessibility pass, which owns their window-space bounds
//! and stable overlay identity namespace.
//!
//! The layer is the single source of truth for overlay state. Each
//! `LayerEntry` carries the public overlay metadata (`id`, `kind`,
//! `bounds`, `exiting`), plus indices into
//! `children` for the optional blocking barrier and the
//! mandatory content subtree. Routing state — hover, capture, focus —
//! lives on `ViewContainer` and is keyed by paths through the unified
//! tree.
//!
//! There is no separate manager or per-overlay state machine: the
//! layer's lifecycle methods (`show_with_options`, `update_overlay`, `dismiss`,
//! `layout_overlays`, `prune_completed_removals`, …) are the only entry points. Routing
//! flows through `ViewContainer::route_event_inner` over the unified
//! spatial index.

use crate::component::ElementNode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::RwLock;

use crate::animation::{AnimatedField, AnimationChannel, AnimationSpec, Transaction};
use crate::component::context::LayoutCtx;
use crate::component::{
    AnyElement, AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler,
    EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::overlay::barrier::BarrierElement;
use crate::overlay::route::{BarrierBehavior, FocusScopeBehavior};
use crate::overlay::types::{OverlayChange, OverlayId, OverlayKind, OverlayShowOptions, Placement};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::environment_for_container;
use crate::state::StateStorage;

/// Counter for generating unique overlay IDs.
static NEXT_OVERLAY_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_overlay_id() -> OverlayId {
    OverlayId::new(NEXT_OVERLAY_ID.fetch_add(1, Ordering::Relaxed))
}

/// Environment scope whose values can affect retained overlay layout without
/// changing the numeric box constraints used by the owner cache.
#[derive(Debug, Clone, Copy, PartialEq)]
enum OverlayLayoutScope {
    Window,
    Anchored(Size),
}

/// Per-overlay record held by the layer. Single source of truth for
/// overlay metadata and child-index bookkeeping.
#[derive(Debug)]
pub struct LayerEntry {
    pub id: OverlayId,
    pub kind: OverlayKind,
    /// Pointer barrier policy, independent of overlay geometry.
    pub barrier: BarrierBehavior,
    /// Focus save/restore policy, independent of overlay geometry.
    pub focus_scope: FocusScopeBehavior,
    /// Index into `children` of this overlay's optional barrier
    /// element. Present for `BarrierBehavior::Modal`, regardless of
    /// geometry.
    barrier_idx: Option<usize>,
    /// Index into `children` of this overlay's content element subtree.
    /// Re-resolve via `content_idx_for(id)` when consumed across
    /// `remove_overlay` / `sync_barrier` calls — those methods reshuffle
    /// indices to keep storage contiguous.
    content_idx: usize,
    /// Computed bounds for the content child (window-relative).
    /// `None` until the first `layout_overlays` pass writes a measured
    /// rect — that method is the single writer of overlay geometry.
    /// Consumers (pointer dispatch, accessibility) treat `None` as
    /// "not yet hittable / not yet visible" so the one-frame gap
    /// between `show_with_options` and the next layout pass cannot leak placeholder
    /// geometry into routing decisions.
    pub bounds: Option<Rect>,
    /// Whether the overlay is retained for an exit transition.
    pub exiting: bool,
    /// Whether a pointer press outside content should dismiss it.
    dismiss_on_outside_press: bool,
    /// Whether `Esc` should dismiss this overlay.
    dismiss_on_escape: bool,
    /// Focused element this overlay extends as a focus region. See
    /// [`OverlayRequest::focus_region_of`](crate::overlay::OverlayRequest::focus_region_of).
    pub focus_region_of: Option<ElementId>,
    /// Resolved (post-flip) placement from the last `layout_overlays` pass.
    /// Drives the callout beak side. `Placement::Point(Point::ZERO)` until
    /// the first anchored layout pass writes a real value; Modal entries
    /// keep this default permanently.
    pub resolved_placement: Placement,
    /// Render-only animated drawn origin.
    ///
    /// `layout_overlays` writes the target via `set_target`; `render` reads
    /// `value()`. `entry.bounds`/`child_bounds` always hold the TARGET origin
    /// (hit-test invariant — only the drawn translate uses the animated value).
    pub(crate) origin_anim: AnimatedField<Point>,
    /// `false` until the first `layout_overlays` pass places this entry.
    ///
    /// Gates snap-vs-tween: the first placement snaps (no animation);
    /// subsequent relocations ease-in-out over ~150 ms.
    pub placed_once: bool,
    /// Complete environment-scope discriminator from the last overlay layout.
    /// The owner's cache keys on id + constraints only, so every transition
    /// between window and anchored scope (and every anchor-size change) must
    /// invalidate the content subtree even when constraints stay identical.
    last_layout_scope: Option<OverlayLayoutScope>,
}

/// Non-content change axes between an entry's current presentation and a
/// freshly re-emitted request: kind, kind class, dismiss policies (audit
/// C-019). Shared by [`OverlayLayerElement::update_overlay`] (fresh-props
/// path) and [`OverlayLayerElement::update_overlay_presentation`]
/// (kind-only path) so both classify onto [`OverlayChange`] identically.
struct PresentationDelta {
    kind_changed: bool,
    kind_class_changed: bool,
    barrier_changed: bool,
    focus_scope_changed: bool,
    outside_changed: bool,
    escape_changed: bool,
}

impl PresentationDelta {
    fn classify(entry: &LayerEntry, kind: &OverlayKind, options: OverlayShowOptions) -> Self {
        Self {
            kind_changed: entry.kind != *kind,
            kind_class_changed: std::mem::discriminant(&entry.kind) != std::mem::discriminant(kind),
            barrier_changed: entry.barrier != options.barrier,
            focus_scope_changed: entry.focus_scope != options.focus_scope,
            outside_changed: entry.dismiss_on_outside_press != options.dismiss_on_outside_press,
            escape_changed: entry.dismiss_on_escape != options.dismiss_on_escape,
        }
    }

    /// Whether the barrier's presence or config can differ under this
    /// delta — the only cases where an update must build and re-sync a
    /// barrier node.
    const fn barrier_relevant(&self) -> bool {
        self.barrier_changed || self.outside_changed || self.escape_changed
    }

    /// Fold onto the two-axis [`OverlayChange`]. `content_changed`
    /// carries the fresh-props path's reconcile outcome; the
    /// presentation-only path passes `false` by construction. The
    /// positional axis is same-variant anchored-placement drift with
    /// unchanged interaction policy — the follow-cursor tooltip path, repositioned by
    /// `layout_overlays` on the next (plain) layout pass.
    const fn change(&self, content_changed: bool) -> OverlayChange {
        OverlayChange {
            structural: content_changed
                || self.kind_class_changed
                || self.barrier_relevant()
                || self.focus_scope_changed,
            positional: self.kind_changed && !self.kind_class_changed,
        }
    }
}

/// Element backing the unified overlay layer. Owns overlay subtrees,
/// per-overlay metadata, and lifecycle operations.
pub struct OverlayLayerElement {
    /// Stable element id.
    id: ElementId,
    /// Owned element subtrees for active overlays plus optional
    /// blocking `BarrierElement`s. Order = z-order: later children
    /// render on top of earlier ones.
    children: Vec<ElementNode>,
    /// Per-child bounds in window-relative coordinates. Drives both
    /// rendering placement and `cached_child_bounds()` for spatial
    /// indexing / hit-testing.
    child_bounds: Vec<Rect>,
    /// Per-overlay metadata. Position in the Vec mirrors z-order.
    entries: Vec<LayerEntry>,
    /// Causal dismiss batches for overlays without a modal barrier.
    ///
    /// A light-dismiss press queues its whole top-to-bottom chain as one
    /// batch, allowing the integration layer to stop at a veto and protect
    /// every ancestor below it. Independent Escape requests remain separate
    /// one-entry batches.
    pending_dismiss_batches: Vec<Vec<OverlayId>>,
    /// Gap between anchor and popup/tooltip.
    pub popup_gap: f32,
    /// Current window size for constraining overlay positions.
    window_size: Size,
    /// Runtime captured at mount; used by `unmount_overlay` so the
    /// reconciler can dispatch overlay-subtree teardown without an
    /// explicit `LifecycleContext` from the call site.
    runtime: Option<crate::lifecycle::RuntimeContext>,
    /// State storage captured at build (`OverlayLayer::build`); used by
    /// `unmount_overlay` so context-free teardown still drops overlay
    /// subtrees' `use_state` slots.
    /// `None` only when the layer was built without state support
    /// (minimal test fixtures).
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    dirty: DirtyFlags,
}

struct RemovedOverlay {
    barrier: Option<ElementNode>,
    content: ElementNode,
}

impl OverlayLayerElement {
    pub fn new() -> Self {
        Self {
            id: ElementId::new(),
            children: Vec::new(),
            child_bounds: Vec::new(),
            entries: Vec::new(),
            pending_dismiss_batches: Vec::new(),
            popup_gap: 4.0,
            window_size: Size::ZERO,
            runtime: None,
            state_storage: None,
            dirty: DirtyFlags::default(),
        }
    }

    /// Update the window size used for constraining overlay positions
    /// and laying out full-window barriers.
    #[inline]
    pub fn set_window_size(&mut self, size: Size) {
        self.window_size = size;
    }

    #[inline]
    #[cfg(test)]
    pub fn window_size(&self) -> Size {
        self.window_size
    }

    /// Show a new overlay with explicit show options.
    pub fn show_with_options(
        &mut self,
        kind: OverlayKind,
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
        options: OverlayShowOptions,
    ) -> OverlayId {
        let element = Reconciler::build_mounted_node(view, build_ctx, mount_ctx);
        let id = next_overlay_id();
        let barrier = barrier_for_behavior(
            options.barrier,
            options.dismiss_on_outside_press,
            options.dismiss_on_escape,
        );
        // Wrap all modal, popup, and tooltip content in a scroll boundary. A
        // non-blocking overlay relies on the boundary to
        // occlude scroll over its bounds; a modal additionally gets the
        // full-window barrier below. Wrapping uniformly means the wrap never
        // changes on a popup<->modal kind flip, so `update_overlay` can
        // reconcile the content *through* the boundary (preserving element
        // state) instead of rebuilding it. See `wrap_for_scroll_occlusion`.
        //
        // Mount the wrapper through the reconciler so lifecycle ownership is
        // complete for both the boundary and its already-built content.
        let mut element = wrap_for_scroll_occlusion(element);
        Reconciler::mount_tree(element.as_element_mut(), mount_ctx);
        // Wrap the barrier in an `ElementNode` and run `mount_tree` so its
        // `on_mount` fires (the barrier owns an `AnimationController` that
        // must be wired to the scheduler here).
        let mounted_barrier = barrier.map(|b| {
            let mut node = ElementNode::new(b);
            Reconciler::mount_tree(node.as_element_mut(), mount_ctx);
            node
        });
        let content_idx = self.add_overlay_child(id, element, mounted_barrier);
        // `add_overlay_child` already pushed a placeholder entry with
        // the correct barrier/content indices; populate the rest of the
        // metadata in place. Bounds intentionally stay `None` — the
        // next `layout_overlays` pass is the sole writer of geometry.
        if let Some(last) = self.entries.last_mut() {
            last.kind = kind.clone();
            last.barrier = options.barrier;
            last.focus_scope = options.focus_scope;
            last.exiting = false;
            last.dismiss_on_outside_press = options.dismiss_on_outside_press;
            last.dismiss_on_escape = options.dismiss_on_escape;
            last.focus_region_of = options.focus_region_of;
            debug_assert_eq!(last.id, id);
            debug_assert_eq!(last.content_idx, content_idx);
            debug_assert!(last.bounds.is_none());
            // Attach the render-only animated origin if not already done
            // (idempotent). The layer may already be mounted when new
            // overlays are shown; `on_mount` covers the batch-at-startup
            // case, this covers runtime `show_with_options` calls.
            if !last.origin_anim.is_attached() {
                last.origin_anim.attach(
                    mount_ctx,
                    crate::frame::Lane::Paint,
                    crate::frame::Activity::Essential,
                );
            }
        }
        id
    }

    /// Update an existing overlay by reconciling it with a new
    /// declarative view. Returns which change axes fired — see
    /// [`OverlayChange`]: structural changes need a scoped overlay-island
    /// relayout, while positional ones only need a repositioning pass
    /// (audit C-019).
    pub fn update_overlay(
        &mut self,
        id: OverlayId,
        kind: OverlayKind,
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
        options: OverlayShowOptions,
    ) -> OverlayChange {
        let Some(entry_pos) = self.entries.iter().position(|e| e.id == id) else {
            return OverlayChange::NONE;
        };

        let delta = PresentationDelta::classify(&self.entries[entry_pos], &kind, options);

        // All modal, popup, and tooltip content is
        // wrapped in a `ScrollBoundaryElement` (see `show_with_options` /
        // `wrap_for_scroll_occlusion`). Because the wrap is uniform it never
        // changes on a popup<->modal kind flip, so EVERY reconcile (including
        // a kind flip with unchanged content type) descends *through* the
        // boundary and reconciles the content in place — preserving element
        // state (scroll offset, field text, in-flight animations). The only
        // kind-specific work left is the barrier add/remove via `sync_barrier`
        // below.
        debug_assert!(
            is_scroll_boundary(
                self.element_for(id)
                    .expect("layer must own element for active overlay"),
            ),
            "overlay content must always be scroll-boundary-wrapped"
        );
        let retained_boundary_id = self
            .element_for(id)
            .expect("layer must own element for active overlay")
            .element_id();

        // Reconcile the content in place, descending through the boundary's
        // child so the wrapper persists. The reconcile borrows the content
        // node; we scope that borrow so it ends before any post-reconcile
        // rebuild re-borrow.
        let (element_changed, type_matched) = {
            let (changed, type_matched) = {
                let content_node = self.overlay_content_node_mut(id, true);
                // `update_overlay` is a fresh-props boundary: the caller has
                // already rebuilt the declarative overlay request, so a clean
                // overlay subtree must not dirty-skip the new view.
                Reconciler::mark_tree_dirty(content_node);
                Reconciler::reconcile_any(view, content_node, build_ctx)
            };
            if type_matched {
                let content_node = self.overlay_content_node_mut(id, true);
                Reconciler::mount_tree(content_node, mount_ctx);
            } else {
                // Content type changed under the retained boundary: rebuild
                // the content and swap it in as the boundary's child, so the
                // wrapper survives even a content-type swap. (A type swap
                // legitimately cannot preserve element state.)
                let new_content = Reconciler::build_mounted_node(view, build_ctx, mount_ctx);
                let child_slot = self
                    .element_for_mut(id)
                    .and_then(|e| {
                        e.as_any_mut()
                            .downcast_mut::<crate::overlay::ScrollBoundaryElement>()
                    })
                    .expect("overlay content is always a scroll boundary")
                    .child_node_mut();
                let mut old = std::mem::replace(child_slot, new_content);
                Reconciler::unmount_tree_with_cleanup(
                    old.as_mut(),
                    build_ctx.state_storage(),
                    mount_ctx.runtime_context(),
                );
                drop(old);
                if let Some(registry) = build_ctx.dirty_registry() {
                    registry.record_layout_changed(retained_boundary_id);
                }
            }
            (changed, type_matched)
        };

        {
            let entry = &mut self.entries[entry_pos];
            entry.exiting = false;
            entry.kind = kind.clone();
            entry.barrier = options.barrier;
            entry.focus_scope = options.focus_scope;
            entry.dismiss_on_outside_press = options.dismiss_on_outside_press;
            entry.dismiss_on_escape = options.dismiss_on_escape;
            entry.focus_region_of = options.focus_region_of;
        }

        // Sync only when the barrier's presence/config can differ. Existing
        // barriers update in place; a fresh node is mounted only for an actual
        // insertion or the defensive non-Barrier fallback.
        if delta.barrier_relevant() {
            self.sync_barrier(
                id,
                barrier_for_behavior(
                    options.barrier,
                    options.dismiss_on_outside_press,
                    options.dismiss_on_escape,
                ),
                mount_ctx,
            );
        }

        delta.change(element_changed || !type_matched)
    }

    /// Update an existing overlay's presentation only — kind, dismiss
    /// policies, focus region — WITHOUT building or reconciling its
    /// content subtree (audit C-019).
    ///
    /// The declarative sync calls this when the emitting provider
    /// element has not rebuilt since the last full sync (its request
    /// carries an unchanged `content_generation`), so the request's
    /// content props are unchanged by construction and the fresh-props
    /// contract of [`Self::update_overlay`] does not apply. Skipping
    /// the content reconcile keeps dirty-skip and paint caches live
    /// inside the overlay subtree. Barrier config is synchronized only when a
    /// relevant axis moves, and an existing barrier is updated in place, so
    /// the steady-state path allocates and mounts no throwaway barrier.
    ///
    /// Returns the same two-axis classification as
    /// [`Self::update_overlay`] with the content axis pinned to
    /// "unchanged".
    pub fn update_overlay_presentation(
        &mut self,
        id: OverlayId,
        kind: OverlayKind,
        mount_ctx: &mut MountContext,
        options: OverlayShowOptions,
    ) -> OverlayChange {
        let Some(entry_pos) = self.entries.iter().position(|e| e.id == id) else {
            return OverlayChange::NONE;
        };
        let delta = PresentationDelta::classify(&self.entries[entry_pos], &kind, options);

        // Sync the barrier only when its presence or config can actually
        // differ; the unchanged case (every follow-cursor pointer-move
        // frame) skips barrier construction/synchronization entirely, which
        // also preserves the live barrier's press/exit state untouched.
        let new_barrier = delta.barrier_relevant().then(|| {
            barrier_for_behavior(
                options.barrier,
                options.dismiss_on_outside_press,
                options.dismiss_on_escape,
            )
        });

        {
            let entry = &mut self.entries[entry_pos];
            entry.exiting = false;
            entry.kind = kind;
            entry.barrier = options.barrier;
            entry.focus_scope = options.focus_scope;
            entry.dismiss_on_outside_press = options.dismiss_on_outside_press;
            entry.dismiss_on_escape = options.dismiss_on_escape;
            entry.focus_region_of = options.focus_region_of;
        }
        if let Some(barrier) = new_barrier {
            self.sync_barrier(id, barrier, mount_ctx);
        }

        delta.change(false)
    }

    /// Dismiss an overlay by id. Returns true if it was found.
    ///
    /// `now` is the container's animation-time snapshot — the start instant
    /// recorded for the exit transition. Threading the same value through
    /// here as the renderer/`prune_completed_removals` keep the exit
    /// completion check (`removal_transition_complete(animation_time)`) on a
    /// single clock, so animated modal dismissal works in the test harness
    /// without manual `advance_time` priming.
    pub fn dismiss(&mut self, id: OverlayId, ctx: &LifecycleContext) -> bool {
        self.dismiss_with_transaction(id, Transaction::default(), ctx)
    }

    /// Dismiss with an explicit exit-transition transaction.
    pub fn dismiss_with_transaction(
        &mut self,
        id: OverlayId,
        transaction: Transaction,
        ctx: &LifecycleContext,
    ) -> bool {
        let Some(entry_pos) = self.entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let element = self
            .element_for_mut(id)
            .expect("layer must own element for active overlay");
        if element.begin_removal_transition(transaction.clone(), ctx) {
            let entry = &mut self.entries[entry_pos];
            entry.exiting = true;
            // Drive the barrier's exit on the same transaction so the scrim
            // and the content fade in lockstep.
            if let Some(barrier) = self.barrier_for_mut(id) {
                barrier.begin_exit(transaction, ctx.animation_time());
            }
        } else {
            self.unmount_overlay(id);
        }
        true
    }

    /// `true` once the barrier (if any) has finished animating out. Returns
    /// `true` for overlays that never installed a barrier so callers can
    /// gate on `content_done && barrier_done` uniformly.
    fn barrier_exit_complete(&self, id: OverlayId, now: Instant) -> bool {
        let Some(entry) = self.get(id) else {
            return true;
        };
        let Some(barrier_idx) = entry.barrier_idx else {
            return true;
        };
        self.children
            .get(barrier_idx)
            .and_then(|c| c.as_any().downcast_ref::<BarrierElement>())
            .is_none_or(|barrier| barrier.exit_complete(now))
    }

    /// Dismiss every overlay immediately (no exit transition).
    #[cfg(test)]
    pub fn dismiss_all(&mut self) {
        let ids: Vec<OverlayId> = self.entries.iter().map(|e| e.id).collect();
        for id in ids {
            self.unmount_overlay(id);
        }
    }

    /// Walk the layer's children, advance each subtree's exit
    /// transition state, and prune entries whose retained removal
    /// completed.
    pub fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        // The container has already run the root `AnyElement` prune walk,
        // which reaches every exposed overlay descendant exactly once. This
        // layer-specific pass owns only entry removal after those descendants
        // have advanced; re-walking them here would duplicate O(subtree) work.
        let mut pruned = false;
        let snapshot: Vec<(OverlayId, bool)> =
            self.entries.iter().map(|e| (e.id, e.exiting)).collect();
        let now = ctx.animation_time();
        for (id, exiting) in snapshot {
            if exiting
                && self
                    .element_for(id)
                    .is_some_and(|elem| elem.removal_transition_complete(ctx))
                && self.barrier_exit_complete(id, now)
            {
                self.unmount_overlay(id);
                pruned = true;
            }
        }
        pruned
    }

    /// Lay out every overlay content subtree: center modal presentation and
    /// anchor/flip/clamp popups and tooltips. The layer's ordinary
    /// [`Element::layout`] pass sizes modal barriers independently.
    ///
    /// Returns whether any overlay's placed bounds changed, a first placement
    /// included.
    pub fn layout_overlays(&mut self, parent_ctx: &mut LayoutCtx<'_>) -> bool {
        let mut moved = false;
        let window_size = self.window_size;
        let popup_gap = self.popup_gap;
        let animation_policy = parent_ctx.animation_policy();
        let entry_ids: Vec<OverlayId> = self.entries.iter().map(|e| e.id).collect();
        for id in entry_ids {
            let entry_pos = self
                .entries
                .iter()
                .position(|e| e.id == id)
                .expect("entry exists");
            let kind = self.entries[entry_pos].kind.clone();
            let scoped_environment = match &kind {
                OverlayKind::Popup { anchor, .. } | OverlayKind::Tooltip { anchor, .. } => Some(
                    environment_for_container(parent_ctx.environment(), anchor.size),
                ),
                OverlayKind::Modal => None,
            };
            // Audit H7: the owner's layout cache keys on id + constraints
            // only — it cannot see the scoped environment. Window and
            // anchored layout are distinct scopes even when they happen to
            // produce numerically equal constraints; anchor-size changes are
            // distinct anchored scopes for the same reason.
            let layout_scope = match &kind {
                OverlayKind::Popup { anchor, .. } | OverlayKind::Tooltip { anchor, .. } => {
                    OverlayLayoutScope::Anchored(anchor.size)
                }
                OverlayKind::Modal => OverlayLayoutScope::Window,
            };
            let scope_changed = {
                let entry = &mut self.entries[entry_pos];
                entry
                    .last_layout_scope
                    .replace(layout_scope)
                    .is_some_and(|previous| previous != layout_scope)
            };
            // Modals always negotiate against the full window. Popups and
            // tooltips honor their declared `PopupWidth` for the horizontal
            // bound — `.fill_width()` inside the popup resolves to that
            // bound. The vertical bound stays at the window for now;
            // `AnchorHeight` isn't a typical popup contract and a `Fixed`
            // height cap can be expressed with `.max_height()` on content.
            let max_width = match &kind {
                OverlayKind::Modal => window_size.width,
                OverlayKind::Popup { anchor, width, .. }
                | OverlayKind::Tooltip { anchor, width, .. } => match width {
                    crate::overlay::PopupWidth::Window => window_size.width,
                    crate::overlay::PopupWidth::AnchorWidth => anchor.size.width,
                    crate::overlay::PopupWidth::Fixed(value) => *value,
                },
            };
            let constraints = BoxConstraints::loose(Size::new(max_width, window_size.height));

            // Single-pass: the overlay lays out its own children here; its
            // window-origin is computed below and stored in `entry.bounds`
            // (consumed by render to translate the subtree).
            let element = self
                .element_for_mut(id)
                .expect("entry has matching element");
            if scope_changed {
                parent_ctx.invalidate_layout_subtree(&*element);
            }
            let size = match scoped_environment.as_ref() {
                Some(environment) => parent_ctx.layout_deferred_root_dyn_in_env(
                    element,
                    constraints,
                    true,
                    environment,
                ),
                None => parent_ctx.layout_deferred_root_dyn(element, constraints, true),
            };

            let (origin, resolved_placement) = match &kind {
                OverlayKind::Popup {
                    anchor,
                    placement,
                    callout,
                    ..
                } => {
                    let effective_gap = popup_gap + callout.map_or(0.0, |c| c.arrow.height);
                    let pos = placement.position(*anchor, size, effective_gap);
                    Self::constrain_to_window(
                        pos,
                        size,
                        window_size,
                        Some((*anchor, *placement, effective_gap)),
                    )
                }
                OverlayKind::Tooltip {
                    anchor,
                    placement,
                    callout,
                    ..
                } => {
                    let effective_gap = popup_gap + callout.map_or(0.0, |c| c.arrow.height);
                    let pos = placement.position(*anchor, size, effective_gap);
                    Self::constrain_to_window(
                        pos,
                        size,
                        window_size,
                        Some((*anchor, *placement, effective_gap)),
                    )
                }
                OverlayKind::Modal => (
                    Point::new(
                        (window_size.width - size.width).max(0.0) * 0.5,
                        (window_size.height - size.height).max(0.0) * 0.5,
                    ),
                    Placement::Point(Point::ZERO),
                ),
            };
            let final_bounds = Rect::new(origin, size);

            // A3: drive the render-only origin animation. First placement
            // snaps (no spec); subsequent relocations ease-in-out ~150 ms —
            // EXCEPT follow-cursor tooltips, which snap every frame so they
            // track the pointer without lag. `entry.bounds`/`child_bounds`
            // carry the TARGET (hit-test invariant); only `render` reads
            // `origin_anim.value()`.
            {
                let follows_cursor = matches!(
                    kind,
                    OverlayKind::Tooltip {
                        follow_cursor: true,
                        ..
                    }
                );
                let entry = &mut self.entries[entry_pos];
                let spec = if entry.placed_once && !follows_cursor {
                    AnimationSpec::ease_in_out(Duration::from_millis(150))
                        .resolve(animation_policy, AnimationChannel::Motion)
                } else {
                    None
                };
                entry.origin_anim.set_target(origin, spec);
                entry.placed_once = true;
            }

            // `layout_overlays` is the single writer of overlay
            // geometry — every other path on the layer treats
            // `entry.bounds` as read-only.
            moved |= self.entries[entry_pos].bounds != Some(final_bounds);
            self.entries[entry_pos].bounds = Some(final_bounds);
            self.entries[entry_pos].resolved_placement = resolved_placement;
            self.set_overlay_bounds(id, final_bounds);
        }
        moved
    }

    /// Constrain an overlay position to stay within window bounds.
    /// For anchored overlays (popups, tooltips), this first tries
    /// flipping to the opposite placement if the overlay overflows,
    /// then clamps to keep it fully visible.
    ///
    /// Returns `(clamped_origin, resolved_placement)` where
    /// `resolved_placement` is the post-flip placement (may equal the input
    /// placement if no flip was taken). For unanchored calls, falls back to
    /// `Placement::Bottom`.
    pub fn constrain_to_window(
        pos: Point,
        size: Size,
        window: Size,
        anchor_info: Option<(Rect, Placement, f32)>,
    ) -> (Point, Placement) {
        let mut x = pos.x;
        let mut y = pos.y;
        let mut resolved = anchor_info.map_or(Placement::Bottom, |(_, p, _)| p);

        if let Some((anchor, placement, gap)) = anchor_info {
            resolved = placement;
            let overflows_right = x + size.width > window.width;
            let overflows_bottom = y + size.height > window.height;
            let overflows_left = x < 0.0;
            let overflows_top = y < 0.0;

            let needs_h = overflows_right || overflows_left;
            let needs_v = overflows_bottom || overflows_top;

            if needs_h || needs_v {
                let flipped = placement.opposite();
                let fp = flipped.position(anchor, size, gap);

                if needs_h && !needs_v {
                    if fp.x >= 0.0 && fp.x + size.width <= window.width {
                        x = fp.x;
                        resolved = flipped;
                    }
                } else if needs_v && !needs_h {
                    if fp.y >= 0.0 && fp.y + size.height <= window.height {
                        y = fp.y;
                        resolved = flipped;
                    }
                } else if fp.x >= 0.0
                    && fp.x + size.width <= window.width
                    && fp.y >= 0.0
                    && fp.y + size.height <= window.height
                {
                    x = fp.x;
                    y = fp.y;
                    resolved = flipped;
                }
            }
        }

        if x + size.width > window.width {
            x = (window.width - size.width).max(0.0);
        }
        if y + size.height > window.height {
            y = (window.height - size.height).max(0.0);
        }
        x = x.max(0.0);
        y = y.max(0.0);

        (Point::new(x, y), resolved)
    }

    /// `true` if any overlay is blocking interaction with the user view.
    #[inline]
    pub fn has_blocking_overlay(&self) -> bool {
        self.entries.iter().any(|e| e.barrier.is_blocking())
    }

    /// Given a `child_idx` into [`OverlayLayerElement::children`] that
    /// resolves to overlay *content*, return the matching sibling
    /// barrier's `child_idx` (if any). Lets the router cancel the
    /// barrier's pending press without exposing `LayerEntry` indexing.
    pub fn barrier_idx_for_content_child(&self, child_idx: usize) -> Option<usize> {
        self.entries
            .iter()
            .find(|e| e.content_idx == child_idx)
            .and_then(|e| e.barrier_idx)
    }

    /// Cancel the in-flight backdrop press flag on the barrier whose
    /// content sibling matches `child_idx`. Returns `true` if a barrier
    /// existed and was cancelled. The router calls this whenever a press
    /// resolves into modal *content* so a press-on-backdrop →
    /// drag-into-content sequence does not later mis-fire dismiss.
    pub fn cancel_barrier_press_for_content_child(&mut self, child_idx: usize) -> bool {
        let owning_id = self
            .entries
            .iter()
            .find(|e| e.content_idx == child_idx)
            .map(|e| e.id);
        let Some(id) = owning_id else { return false };
        if let Some(barrier) = self.barrier_for_mut(id) {
            barrier.cancel_press();
            true
        } else {
            false
        }
    }

    /// Cancel every in-flight modal-barrier press without requesting dismiss.
    /// Used when positional routing deliberately misses while topology awaits
    /// layout, so a later authoritative release cannot complete an old press.
    pub(crate) fn cancel_all_barrier_presses(&mut self) {
        let barrier_indices: Vec<usize> = self
            .entries
            .iter()
            .filter_map(|entry| entry.barrier_idx)
            .collect();
        for index in barrier_indices {
            if let Some(barrier) = self
                .children
                .get_mut(index)
                .and_then(|child| child.as_any_mut().downcast_mut::<BarrierElement>())
            {
                barrier.cancel_press();
            }
        }
    }

    /// Request Esc dismissal from the topmost active overlay, regardless of
    /// its barrier policy.
    ///
    /// Z-order is the sole authority: an upper popup is considered before a
    /// lower modal. If the top route opted out, this returns `None` without
    /// scanning lower entries, allowing Esc to route to focused content while
    /// preventing punch-through dismissal behind that route.
    pub fn request_dismiss_topmost_escape(&mut self) -> Option<OverlayId> {
        let (target, dismiss_on_escape, blocking) = self
            .entries
            .iter()
            .rev()
            .find(|entry| !entry.exiting)
            .map(|entry| {
                (
                    entry.id,
                    entry.dismiss_on_escape,
                    entry.barrier.is_blocking(),
                )
            })?;
        if !dismiss_on_escape {
            return None;
        }
        if blocking {
            self.barrier_for_mut(target)?.request_dismiss();
        } else {
            self.request_non_blocking_dismiss(target);
        }
        Some(target)
    }

    /// Drain pending dismiss work as independent causal batches. IDs within a
    /// batch are ordered topmost-first; a veto protects the remainder of that
    /// batch without suppressing unrelated work.
    pub(crate) fn take_dismiss_batches(&mut self) -> Vec<Vec<OverlayId>> {
        let mut batches: Vec<Vec<OverlayId>> = self
            .take_barrier_dismiss_requests()
            .into_iter()
            .map(|id| vec![id])
            .collect();
        batches.append(&mut self.pending_dismiss_batches);
        batches
    }

    /// `true` if any barrier currently has a pending dismiss request.
    pub fn has_dismiss_request(&self) -> bool {
        !self.pending_dismiss_batches.is_empty() || self.any_barrier_has_dismiss_request()
    }

    /// Request dismissal of every non-blocking overlay in the
    /// light-dismiss chain when a pointer press occurs outside their
    /// content and anchor bounds. Returns the dismissed ids, topmost
    /// first.
    ///
    /// Platform convention (macOS menus, WinUI light-dismiss) closes
    /// the WHOLE chain of open transient surfaces on one outside press
    /// — not one surface per click. Walking top-down in z-order, an
    /// entry survives when:
    ///
    /// - its content bounds or anchor contain the press, or
    /// - its content anchors a *surviving* entry above it (dismissing
    ///   the parent of a live anchored child would orphan the child —
    ///   this keeps a menu→submenu chain open when the press lands in
    ///   the submenu), or
    /// - it opted out of outside-click dismissal, or
    /// - it is pre-layout (`bounds == None`): not yet hittable, so an
    ///   outside-click in this frame falls through to underlying UI
    ///   rather than racing the layout pass.
    ///
    /// Every other light-dismiss entry is queued for dismissal.
    pub fn request_dismiss_non_blocking_chain_at(&mut self, point: Point) -> Vec<OverlayId> {
        // Anchor rects of surviving entries seen so far in the
        // top-down walk. An entry whose content intersects one of
        // these is the logical parent of a surviving child.
        let mut surviving_anchors: Vec<Rect> = Vec::new();
        let mut dismissed: Vec<OverlayId> = Vec::new();
        for entry in self.entries.iter().rev() {
            if entry.exiting || entry.barrier.is_blocking() {
                continue;
            }
            let contains_point = entry.bounds.is_some_and(|b| b.contains(point))
                || Self::kind_anchor_contains(&entry.kind, point);
            let anchors_survivor = entry
                .bounds
                .is_some_and(|b| surviving_anchors.iter().any(|a| b.intersects(a)));
            let dismissable = entry.dismiss_on_outside_press && entry.bounds.is_some();
            if contains_point || anchors_survivor || !dismissable {
                if let Some(anchor) = Self::kind_anchor_rect(&entry.kind) {
                    surviving_anchors.push(anchor);
                }
            } else {
                dismissed.push(entry.id);
            }
        }
        if !dismissed.is_empty() {
            self.request_non_blocking_dismiss_batch(dismissed.clone());
        }
        dismissed
    }

    /// Return the active overlays in z-order (bottom to top).
    #[inline]
    pub fn entries(&self) -> &[LayerEntry] {
        &self.entries
    }

    /// Number of active overlays.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` if there are no active overlays.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up an entry by id.
    #[inline]
    pub fn get(&self, id: OverlayId) -> Option<&LayerEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Mutable lookup by id.
    #[inline]
    pub fn get_mut(&mut self, id: OverlayId) -> Option<&mut LayerEntry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    /// Bounds of every overlay currently mounted as a focus region for
    /// the given focused element id. Used by the press-dispatch
    /// outside-press blur check to extend the focused element's "owned
    /// region" with attached overlays (see
    /// [`OverlayRequest::focus_region_of`](crate::overlay::OverlayRequest::focus_region_of)).
    /// Skips entries whose bounds are not yet known (first frame after
    /// `show_with_options`, before the next `layout_overlays` pass).
    pub fn focus_region_bounds_for(&self, focused: ElementId) -> Vec<Rect> {
        self.entries
            .iter()
            .filter(|entry| entry.focus_region_of == Some(focused))
            .filter_map(|entry| entry.bounds)
            .collect()
    }

    /// Update the bounds of an overlay's content child (e.g. after
    /// layout). Mirrors the change onto `cached_child_bounds()` so
    /// rendering stays in sync. Test helpers and any caller that has
    /// a measured rect can stage one here; the layout pass remains
    /// the canonical writer in production.
    #[cfg(test)]
    pub fn set_bounds(&mut self, id: OverlayId, bounds: Rect) {
        if let Some(entry) = self.get_mut(id) {
            entry.bounds = Some(bounds);
        }
        self.set_overlay_bounds(id, bounds);
    }

    // ---- low-level child storage / barrier helpers ----

    /// Append a new overlay's element subtree to the layer. If a
    /// `barrier` is supplied (for `BarrierBehavior::Modal`) it is inserted
    /// immediately before the content child so painter's-algorithm
    /// renders it behind the content. Returns the content child index.
    /// Internal — `show_with_options` is the public path.
    fn add_overlay_child(
        &mut self,
        id: OverlayId,
        element: ElementNode,
        barrier: Option<ElementNode>,
    ) -> usize {
        let barrier_idx = barrier.map(|b| {
            let idx = self.children.len();
            self.children.push(b);
            self.child_bounds.push(Rect::ZERO);
            idx
        });
        let content_idx = self.children.len();
        self.children.push(element);
        self.child_bounds.push(Rect::ZERO);
        // `show_with_options` overwrites this placeholder entry with the
        // fully-populated metadata; we push so `barrier_idx` is in
        // place before the caller fills the rest. Bounds stay `None`
        // until the next `layout_overlays` pass.
        self.entries.push(LayerEntry {
            id,
            kind: OverlayKind::Modal,
            barrier: BarrierBehavior::None,
            focus_scope: FocusScopeBehavior::Inherit,
            barrier_idx,
            content_idx,
            bounds: None,
            exiting: false,
            dismiss_on_outside_press: false,
            dismiss_on_escape: false,
            focus_region_of: None,
            resolved_placement: Placement::Point(Point::ZERO),
            origin_anim: AnimatedField::new(Point::ZERO),
            placed_once: false,
            last_layout_scope: None,
        });
        content_idx
    }

    /// Synchronize one entry's barrier without ever mounting a throwaway node.
    /// Existing barriers preserve their interaction/animation state while
    /// receiving config in place. Actual insertion/replacement mounts the new
    /// subtree first; actual replacement/removal deep-unmounts the retired
    /// subtree before it is dropped.
    fn sync_barrier(
        &mut self,
        id: OverlayId,
        barrier: Option<BarrierElement>,
        mount_ctx: &mut MountContext,
    ) {
        let Some(entry_pos) = self.entries.iter().position(|e| e.id == id) else {
            return;
        };
        let existing_barrier_idx = self.entries[entry_pos].barrier_idx;
        let mut retired = None;

        match (existing_barrier_idx, barrier) {
            (Some(idx), Some(new_barrier)) => {
                // CRITICAL: do NOT `mem::replace` the existing barrier
                // when one is already mounted. Replacing wipes the
                // press-release state machine (`press_started`,
                // `dismiss_requested`) and the exit-transition progress.
                // Production rebuilds happen mid-click constantly
                // (async observables, focus changes, hover state); a
                // replace here used to silently eat the user's click —
                // press recorded on barrier A, rebuild swaps in barrier
                // B (with `press_started = false`), release sees no
                // pending press, no dismiss requested. Update config in
                // place instead.
                if let Some(existing) = self.children[idx]
                    .as_any_mut()
                    .downcast_mut::<BarrierElement>()
                {
                    existing.set_backdrop_color(new_barrier.backdrop_color());
                    existing.set_dismiss_on_backdrop(new_barrier.dismiss_on_backdrop());
                    existing.set_dismiss_on_escape(new_barrier.dismiss_on_escape());
                    return;
                }
                // Fallback for the genuinely unreachable case where the
                // child at `idx` isn't a `BarrierElement` (e.g. a
                // future refactor changes the storage). Fall back to
                // replace so the layer keeps working.
                let mut node = ElementNode::new(new_barrier);
                Reconciler::mount_tree(node.as_mut(), mount_ctx);
                retired = Some(std::mem::replace(&mut self.children[idx], node));
            }
            (Some(idx), None) => {
                retired = Some(self.children.remove(idx));
                self.child_bounds.remove(idx);
                for e in &mut self.entries {
                    if let Some(b) = e.barrier_idx
                        && b > idx
                    {
                        e.barrier_idx = Some(b - 1);
                    }
                    if e.content_idx > idx {
                        e.content_idx -= 1;
                    }
                }
                self.entries[entry_pos].barrier_idx = None;
            }
            (None, Some(new_barrier)) => {
                let insert_at = self.entries[entry_pos].content_idx;
                let mut node = ElementNode::new(new_barrier);
                Reconciler::mount_tree(node.as_mut(), mount_ctx);
                self.children.insert(insert_at, node);
                self.child_bounds.insert(insert_at, Rect::ZERO);
                for e in &mut self.entries {
                    if e.content_idx >= insert_at {
                        e.content_idx += 1;
                    }
                    if let Some(b) = e.barrier_idx
                        && b >= insert_at
                    {
                        e.barrier_idx = Some(b + 1);
                    }
                }
                self.entries[entry_pos].barrier_idx = Some(insert_at);
            }
            (None, None) => {}
        }

        if let Some(mut retired) = retired {
            Reconciler::unmount_tree_with_cleanup(
                retired.as_mut(),
                self.state_storage.as_ref(),
                mount_ctx.runtime_context(),
            );
        }
    }

    /// Remove the entry and deep-unmount its barrier and content as one
    /// lifecycle batch.
    fn unmount_overlay(&mut self, id: OverlayId) {
        if let Some(mut removed) = self.remove_overlay(id) {
            let runtime = self
                .runtime
                .as_ref()
                .expect("overlay layer must be mounted before unmount_overlay");
            let nodes = removed
                .barrier
                .iter_mut()
                .map(ElementNode::as_mut)
                .chain(std::iter::once(removed.content.as_mut()));
            Reconciler::unmount_trees_with_cleanup(nodes, self.state_storage.as_ref(), runtime);
        }
    }

    /// Detach an overlay's barrier and content from layer storage and return
    /// both still-mounted subtrees to the lifecycle owner. Repacks the
    /// remaining entries' indices.
    fn remove_overlay(&mut self, id: OverlayId) -> Option<RemovedOverlay> {
        let entry_pos = self.entries.iter().position(|e| e.id == id)?;
        let mut entry = self.entries.remove(entry_pos);
        entry.origin_anim.detach();

        let mut to_remove: Vec<(usize, bool)> = Vec::with_capacity(2);
        if let Some(barrier_idx) = entry.barrier_idx {
            to_remove.push((barrier_idx, false));
        }
        to_remove.push((entry.content_idx, true));
        to_remove.sort_by_key(|&(idx, _)| std::cmp::Reverse(idx));

        let mut content: Option<ElementNode> = None;
        let mut barrier: Option<ElementNode> = None;
        for (idx, is_content) in to_remove {
            let removed = self.children.remove(idx);
            self.child_bounds.remove(idx);
            if is_content {
                content = Some(removed);
            } else {
                barrier = Some(removed);
            }
            for e in &mut self.entries {
                if e.content_idx > idx {
                    e.content_idx -= 1;
                }
                if let Some(b) = e.barrier_idx
                    && b > idx
                {
                    e.barrier_idx = Some(b - 1);
                }
            }
        }
        Some(RemovedOverlay {
            barrier,
            content: content.expect("overlay entry must own a content child"),
        })
    }

    /// Return the `child_idx` of an overlay's content element inside
    /// `OverlayLayerElement::children`. The router uses this when
    /// seeding the auto-focus walk's path prefix (`[1, content_idx]`).
    pub fn content_idx_for(&self, id: OverlayId) -> Option<usize> {
        self.get(id).map(|e| e.content_idx)
    }

    /// Swap an overlay's stored content node, returning the old one.
    ///
    /// Test-only since the uniform-wrap change: the production reconcile path
    /// always descends *through* the boundary (content-type swaps replace the
    /// boundary's child, not the stored node), so the only remaining caller is
    /// the storage-bookkeeping unit test.
    #[cfg(test)]
    fn replace_element(&mut self, id: OverlayId, new_element: ElementNode) -> Option<ElementNode> {
        let idx = self.content_idx_for(id)?;
        Some(std::mem::replace(&mut self.children[idx], new_element))
    }

    /// Mirror an overlay's content bounds onto `cached_child_bounds`.
    /// Called by `layout_overlays` after each entry's content is
    /// measured.
    fn set_overlay_bounds(&mut self, id: OverlayId, bounds: Rect) {
        if let Some(idx) = self.content_idx_for(id) {
            self.child_bounds[idx] = bounds;
        }
    }

    /// Borrow the content element for an overlay id.
    pub fn element_for(&self, id: OverlayId) -> Option<&dyn AnyElement> {
        let idx = self.content_idx_for(id)?;
        self.children.get(idx).map(|c| c.as_ref())
    }

    /// Mutably borrow the content element for an overlay id.
    pub fn element_for_mut(&mut self, id: OverlayId) -> Option<&mut dyn AnyElement> {
        let idx = self.content_idx_for(id)?;
        self.children.get_mut(idx).map(|c| c.as_mut())
    }

    /// Mutably borrow the element that the declarative reconcile should
    /// target for an overlay id.
    ///
    /// For non-blocking overlays the stored element is a
    /// [`ScrollBoundaryElement`] wrapping the real content; reconciling that
    /// wrapper against a fresh content view would tear it down on every
    /// frame (the boundary's element type never matches the content view).
    /// When `wrapped` is true we therefore descend into the boundary's child
    /// so the wrapper persists. When false the stored element *is* the
    /// content and is returned directly.
    ///
    /// `wrapped` must equal `is_scroll_boundary(stored)`; the caller computes
    /// it once and threads it through to keep the two borrows disjoint.
    fn overlay_content_node_mut(&mut self, id: OverlayId, wrapped: bool) -> &mut dyn AnyElement {
        let stored = self
            .element_for_mut(id)
            .expect("layer must own element for active overlay");
        if wrapped {
            stored
                .as_any_mut()
                .downcast_mut::<crate::overlay::ScrollBoundaryElement>()
                .expect("wrapped ⇒ stored element is a scroll boundary")
                .child_node_mut()
                .as_element_mut()
        } else {
            stored
        }
    }

    /// Borrow the barrier for an overlay id, if one is installed.
    pub fn barrier_for_mut(&mut self, id: OverlayId) -> Option<&mut BarrierElement> {
        let entry = self.entries.iter().find(|e| e.id == id)?;
        let barrier_idx = entry.barrier_idx?;
        self.children
            .get_mut(barrier_idx)?
            .as_any_mut()
            .downcast_mut::<BarrierElement>()
    }

    /// Drain `dismiss_requested` from each blocking overlay's barrier.
    fn take_barrier_dismiss_requests(&mut self) -> Vec<OverlayId> {
        let mut ids = Vec::new();
        let pairs: Vec<(OverlayId, usize)> = self
            .entries
            .iter()
            .rev()
            .filter_map(|e| e.barrier_idx.map(|idx| (e.id, idx)))
            .collect();
        for (id, idx) in pairs {
            if let Some(child) = self.children.get_mut(idx)
                && let Some(barrier) = child.as_any_mut().downcast_mut::<BarrierElement>()
                && barrier.take_dismiss_requested()
            {
                ids.push(id);
            }
        }
        ids
    }

    fn request_non_blocking_dismiss(&mut self, id: OverlayId) {
        self.request_non_blocking_dismiss_batch(vec![id]);
    }

    fn request_non_blocking_dismiss_batch(&mut self, mut ids: Vec<OverlayId>) {
        ids.retain(|id| {
            !self
                .pending_dismiss_batches
                .iter()
                .any(|batch| batch.contains(id))
        });
        if !ids.is_empty() {
            self.pending_dismiss_batches.push(ids);
        }
    }

    fn kind_anchor_contains(kind: &OverlayKind, point: Point) -> bool {
        Self::kind_anchor_rect(kind).is_some_and(|anchor| anchor.contains(point))
    }

    fn kind_anchor_rect(kind: &OverlayKind) -> Option<Rect> {
        match kind {
            OverlayKind::Popup { anchor, .. } | OverlayKind::Tooltip { anchor, .. } => {
                Some(*anchor)
            }
            OverlayKind::Modal => None,
        }
    }

    fn any_barrier_has_dismiss_request(&self) -> bool {
        self.entries.iter().any(|e| {
            e.barrier_idx
                .and_then(|idx| self.children.get(idx))
                .and_then(|c| c.as_any().downcast_ref::<BarrierElement>())
                .is_some_and(BarrierElement::dismiss_requested)
        })
    }
}

impl Default for OverlayLayerElement {
    fn default() -> Self {
        Self::new()
    }
}

fn barrier_for_behavior(
    behavior: BarrierBehavior,
    dismiss_on_outside_press: bool,
    dismiss_on_escape: bool,
) -> Option<BarrierElement> {
    match behavior {
        BarrierBehavior::Modal { backdrop } => Some(BarrierElement::with_dismiss_on_escape(
            backdrop,
            dismiss_on_outside_press,
            dismiss_on_escape,
        )),
        BarrierBehavior::None | BarrierBehavior::DismissOnOutsidePress => None,
    }
}

/// Wrap an overlay's already-mounted content node in a
/// [`ScrollBoundaryElement`] so scroll over the overlay's bounds is
/// occluded from whatever sits behind it.
///
/// All overlay content is wrapped uniformly — popups, tooltips, and modals.
/// A non-blocking overlay relies on the boundary alone to occlude
/// scroll over its bounds; a modal additionally has its full-window barrier
/// occlude the backdrop, while the boundary occludes the modal's own content
/// region exactly as a popup's is. Wrapping uniformly keeps the wrap from
/// changing on a popup<->modal kind flip, so `update_overlay` reconciles the
/// content *through* the boundary (preserving element state) rather than
/// rebuilding it.
///
/// The boundary is a transparent single-child wrapper. It implements
/// `Lifecycle` only for the removal-transition hooks, which are not recursive;
/// mount/unmount recursion remains framework-owned. Its child is already
/// mounted when wrapped, then the caller mounts the new boundary tree through
/// [`Reconciler::mount_tree`]. The child's one-shot lifecycle adapter makes
/// that revisit a no-op while still establishing the wrapper as a correctly
/// mounted node with normal recursive ownership.
fn wrap_for_scroll_occlusion(element: ElementNode) -> ElementNode {
    ElementNode::new(crate::overlay::ScrollBoundaryElement::new(element))
}

/// `true` if `element` is the [`ScrollBoundaryElement`] wrapper the layer
/// installs around overlay content. Used by `update_overlay` to reconcile an
/// overlay's content *through* the wrapper (the boundary's own element type
/// never matches a fresh content view).
fn is_scroll_boundary(element: &dyn AnyElement) -> bool {
    element
        .as_any()
        .is::<crate::overlay::ScrollBoundaryElement>()
}

impl Element for OverlayLayerElement {
    fn sized_by_parent(&self) -> bool {
        true
    }

    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        constraints.constrain(Size::new(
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
        ))
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // The layer fills the full window. Barriers cover that same window;
        // each is laid out here (single pass) and recorded at full-window
        // local bounds. Overlay *content* layout runs inside
        // `OverlayLayerElement::layout_overlays`, called by
        // `ViewContainer::layout` while a `LayoutContext` is alive — that
        // path is the single writer of content geometry.
        let own = Element::compute_size(self, constraints);

        // Snapshot barrier indices so we can lay each out via the owner
        // without holding an immutable borrow of `self.entries` across the
        // mutable child borrows.
        let barrier_indices: Vec<usize> = self
            .entries
            .iter()
            .filter_map(|entry| entry.barrier_idx)
            .collect();
        for barrier_idx in barrier_indices {
            let _ = ctx.layout_child(&mut self.children[barrier_idx], constraints, true);
            self.child_bounds[barrier_idx] = Rect::new(Point::ZERO, own);
        }

        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        for entry in &self.entries {
            if let Some(barrier_idx) = entry.barrier_idx {
                let barrier_bounds = self.child_bounds[barrier_idx];
                ctx.push_transform(crate::layout::Transform2D::translate(
                    barrier_bounds.origin.x,
                    barrier_bounds.origin.y,
                ));
                self.children[barrier_idx].render(ctx, barrier_bounds.size);
                ctx.pop_transform();
            }
            let content_bounds = self.child_bounds[entry.content_idx];
            // Use the animated origin for the drawn translate. The layer
            // fills the window in window-local coords (identity at the
            // layer root) so `animated_frame` is window-space.
            let animated_origin = entry.origin_anim.value();
            let animated_frame = crate::layout::Rect::new(animated_origin, content_bounds.size);

            // Determine callout style and anchor, if any.
            let callout = match &entry.kind {
                OverlayKind::Popup { callout, .. } | OverlayKind::Tooltip { callout, .. } => {
                    *callout
                }
                OverlayKind::Modal => None,
            };
            let anchor = match &entry.kind {
                OverlayKind::Popup { anchor, .. } | OverlayKind::Tooltip { anchor, .. } => {
                    Some(*anchor)
                }
                OverlayKind::Modal => None,
            };

            // Paint callout background (shadow + outline) BEFORE content
            // so the content subtree draws on top.
            if let (Some(style), Some(anchor_rect)) = (callout, anchor) {
                crate::overlay::callout::paint_callout(
                    ctx,
                    animated_frame,
                    anchor_rect,
                    entry.resolved_placement,
                    &style,
                );
            }

            ctx.push_transform(crate::layout::Transform2D::translate(
                animated_origin.x,
                animated_origin.y,
            ));
            self.children[entry.content_idx].render(ctx, content_bounds.size);
            ctx.pop_transform();
        }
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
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

    fn element_id(&self) -> ElementId {
        self.id
    }
}

/// View that produces an empty `OverlayLayerElement`. Internal —
/// callers never construct this directly; `OverlayHost` owns the layer.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OverlayLayer;

impl View for OverlayLayer {
    type Element = OverlayLayerElement;

    fn build(&self, ctx: &mut crate::component::BuildContext) -> Self::Element {
        let mut element = OverlayLayerElement::new();
        // Captured so context-free `unmount_overlay` teardown can clean
        // `StateStorage`.
        element.state_storage = ctx.state_storage().cloned();
        element
    }

    fn rebuild(
        &self,
        _element: &mut Self::Element,
        _ctx: &mut crate::component::BuildContext,
    ) -> bool {
        false
    }
}

impl Lifecycle for OverlayLayerElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.runtime = Some(ctx.runtime_context().clone());
        // Attach render-only animated origin fields for any entries that
        // were pushed before this mount (e.g. via `show_with_options` pre-mount).
        // `Lane::Paint`: origin animation is render-only.
        for entry in &mut self.entries {
            if !entry.origin_anim.is_attached() {
                entry.origin_anim.attach(
                    ctx,
                    crate::frame::Lane::Paint,
                    crate::frame::Activity::Essential,
                );
            }
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        for entry in &mut self.entries {
            entry.origin_anim.detach();
        }
        self.runtime = None;
    }
}

impl EventHandler for OverlayLayerElement {
    fn on_event(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests;
