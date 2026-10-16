//! Keyed cross-fade switcher.
//!
//! [`AnimatedContent`] cross-fades between two children when its `Key`
//! changes. The outgoing child stays mounted at zero opacity until the
//! cross-fade completes, then drops; the new child fades in from zero
//! over the same duration.
//!
//! Useful for "swap one panel for another smoothly" patterns — tab
//! switches, query-result transitions, status badges. To also tween the
//! container's size as the children swap, compose with
//! [`AnimatedSize`][super::AnimatedSize] via
//! [`AnimationModifiers::animated_size`][crate::component::AnimationModifiers::animated_size]:
//!
//! ```ignore
//! view
//!     .animated_content(tab_id, || render_tab_body(tab_id))
//!     .animated_size(AnimationSpec::ease_out(Duration::from_millis(180)))
//! ```
//!
//! ## AnimationSpec policy
//!
//! Cross-fade is an `Opacity`-channel animation — `Disabled` snaps and
//! `ReducedMotion` runs a brief tween. See [`AnimationPolicy`].
//!
//! ## Push-based fade
//!
//! Each child's opacity is driven by its own [`AnimationController`] +
//! [`Arc<Tween<f32>>`] + [`Arc<dyn Animation<f32>>`]. The
//! controller's progress (`0 → 1`) feeds the tween, whose endpoints
//! carry the visual alpha (from / to). Value-change listeners installed
//! via [`MountContext::observe`] on `Lane::Paint` mark the element
//! **paint-only** (ADR-032 / audit H9) — the alphas are consumed solely
//! in `render()`, so each tick repaints from the retained primitive
//! cache without recompose/reconcile/layout. The outgoing cell's drop
//! is provoked by a status listener that marks the element
//! rebuild-dirty once when the fade-out completes.

use std::marker::PhantomData;
use std::sync::Arc;

use crate::animation::{
    Animation, AnimationChannel, AnimationController, AnimationExt, AnimationPolicy, AnimationSpec,
    AnimationStatus, ListenerHandle, ResolvedAnimationSpec, Tween,
};
use crate::component::{AnyView, BuildContext, DirtyFlags, Element, ElementNode, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reactive::DirtyRegistry;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::scheduler::SchedulerBinding;

/// Keyed cross-fade switcher view.
///
/// `Key` identifies the currently-displayed content. When `Key` changes
/// between rebuilds, the existing child fades out and a new child
/// (produced by `build`) fades in using the complete authored animation.
///
/// `Key: Clone + PartialEq + Send + 'static` so we can compare against
/// the previously stored key and update it without borrowing issues.
pub struct AnimatedContent<Key, Build, V>
where
    Key: Clone + PartialEq + Send + 'static,
    Build: Fn() -> V + Send + Sync + 'static,
    V: View,
{
    key: Key,
    build: Build,
    animation: AnimationSpec,
    _view: PhantomData<fn() -> V>,
}

impl<Key, Build, V> AnimatedContent<Key, Build, V>
where
    Key: Clone + PartialEq + Send + 'static,
    Build: Fn() -> V + Send + Sync + 'static,
    V: View,
{
    /// Build an [`AnimatedContent`] that cross-fades when `key` changes.
    #[inline]
    pub fn new(key: Key, build: Build, animation: AnimationSpec) -> Self {
        Self {
            key,
            build,
            animation,
            _view: PhantomData,
        }
    }
}

impl<Key, Build, V> View for AnimatedContent<Key, Build, V>
where
    Key: Clone + PartialEq + Send + 'static,
    Build: Fn() -> V + Send + Sync + 'static,
    V: View,
{
    type Element = AnimatedContentElement<Key>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let view = (self.build)();
        let current = view.build_any(ctx);

        AnimatedContentElement {
            id: ElementId::new(),
            key: self.key.clone(),
            current,
            // First child mounts fully visible — no entry tween. Both
            // endpoints sit at 1.0 so `lerp(progress)` is always 1.0
            // until the first key change retargets them.
            current_tween: Arc::new(Tween::new(1.0, 1.0)),
            current_controller: None,
            current_animation: None,
            current_subscription: None,
            outgoing: None,
            child_bounds: vec![Rect::ZERO],
            animation: self.animation.clone(),
            resolved_animation: self
                .animation
                .resolve(ctx.animation_policy(), AnimationChannel::Opacity),
            scheduler: None,
            dirty_registry: None,
            policy: ctx.animation_policy(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): a key switch replaces the
    /// subtree (structural, with the outgoing side fading); a same-key
    /// rebuild passes the child's outcome through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let mut outcome = RebuildOutcome::NoChange;
        element.policy = ctx.animation_policy();
        let resolved = self
            .animation
            .resolve(element.policy, AnimationChannel::Opacity);

        if element.key != self.key {
            // Snapshot the OUTGOING side before we mutate any state.
            let outgoing_start_alpha = element
                .current_animation
                .as_ref()
                .map_or(1.0, |a| a.value());
            let old_current = std::mem::replace(&mut element.current, {
                let view = (self.build)();
                Reconciler::build_settled(&view, ctx)
            });
            let old_tween =
                std::mem::replace(&mut element.current_tween, Arc::new(Tween::new(0.0, 1.0)));
            let old_controller = element.current_controller.take();
            let old_animation = element.current_animation.take();
            let old_subscription = element.current_subscription.take();

            // ─── Wire the NEW incoming animation. ───
            if let Some(scheduler) = element.scheduler.clone() {
                let new_controller = AnimationController::new(
                    &scheduler,
                    crate::frame::Lane::Paint,
                    crate::frame::Activity::Essential,
                );
                let new_animation: Arc<dyn Animation<f32>> =
                    Arc::clone(&element.current_tween).animate(new_controller.animation());
                let new_subscription = element
                    .dirty_registry
                    .clone()
                    .map(|registry| subscribe_for_dirty(&new_animation, registry, element.id));
                if let Some(animation) = resolved.clone() {
                    new_controller.set_value(0.0);
                    new_controller.animate_to(1.0, animation);
                } else {
                    new_controller.set_value(1.0);
                }
                element.current_controller = Some(new_controller);
                element.current_animation = Some(new_animation);
                element.current_subscription = new_subscription;
            }

            // ─── Repurpose the OLD animation as the outgoing fade-out. ───
            if let (Some(spec), Some(controller), Some(animation)) =
                (resolved.clone(), old_controller, old_animation)
            {
                old_tween.retarget(outgoing_start_alpha, 0.0);
                // Completion trigger (audit H9): per-tick value listeners
                // ride the PAINT path, so nothing else provokes the
                // rebuild that performs the fade-complete drop. Mark the
                // element rebuild-dirty exactly once when the fade-out
                // settles — the drop changes children, which is a
                // rebuild-class change. Reset before attaching so the
                // reset's `Dismissed` status is not confused with the
                // terminal `Dismissed` of an autoreversing spec. Attach
                // before `animate_to` so explicit zero-duration specs are
                // still observed.
                controller.set_value(0.0);
                let completion_trigger = element.dirty_registry.clone().map(|registry| {
                    let id = element.id;
                    animation.add_status_listener(move |status| {
                        if matches!(
                            status,
                            AnimationStatus::Completed | AnimationStatus::Dismissed
                        ) {
                            registry.mark_dirty(id);
                        }
                    })
                });
                controller.animate_to(1.0, spec);
                // Rapid re-key mid-fade: the assignment below replaces any
                // in-flight previous cell — deep-clean it first so its
                // subtree isn't dropped wholesale.
                element.drop_outgoing(&ctx.lifecycle_context());
                element.outgoing = Some(OutgoingCell {
                    element: old_current,
                    tween: old_tween,
                    controller,
                    animation,
                    _subscription: old_subscription,
                    _completion_trigger: completion_trigger,
                });
            } else {
                // Policy-disabled and never-mounted re-keys have no fade to
                // ride. The displaced subtree still goes through the blessed
                // deep teardown; a wholesale drop would leak subscriptions.
                let mut old_current = old_current;
                let lifecycle_ctx = ctx.lifecycle_context();
                Reconciler::unmount_tree_with_cleanup(
                    old_current.as_mut(),
                    lifecycle_ctx.state_storage(),
                    lifecycle_ctx.runtime(),
                );
            }

            element.key = self.key.clone();
            element.resolved_animation = resolved.clone();
            outcome = RebuildOutcome::StructureChanged;
        } else {
            if element.apply_resolved_animation_change(resolved.clone()) {
                outcome = outcome.merge(RebuildOutcome::ContentChanged);
            }
            // Same key — reconcile the current child against the latest
            // closure output. View type must match for an in-place
            // rebuild; otherwise the reconciler falls back to a fresh
            // build, which is fine.
            let view = (self.build)();
            let (child_outcome, matched) =
                Reconciler::reconcile_any_with_outcome(&view, element.current.as_mut(), ctx);
            if !matched {
                // Reached when a type-erased parent hands this element an
                // `AnimatedContent` with another view type under the same
                // key: the element type depends on the key type only. The
                // replaced child goes through the blessed deep teardown
                // (audit A5/H9).
                let mut old =
                    std::mem::replace(&mut element.current, Reconciler::build_settled(&view, ctx));
                let lifecycle_ctx = ctx.lifecycle_context();
                Reconciler::unmount_tree_with_cleanup(
                    old.as_mut(),
                    lifecycle_ctx.state_storage(),
                    lifecycle_ctx.runtime(),
                );
                outcome = RebuildOutcome::StructureChanged;
            } else {
                outcome = outcome.merge(child_outcome);
            }
        }

        if element.animation != self.animation {
            element.animation = self.animation.clone();
            outcome = outcome.merge(RebuildOutcome::ContentChanged);
        }

        // Drop outgoing once its complete timeline has settled —
        // through the deep teardown; the cell is invisible to the
        // reconciler's walks, so this drop is its only cleanup chance.
        // The rebuild pass that runs this check is provoked by the
        // cell's completion trigger (per-tick fade marks are paint-only
        // and never reach rebuild).
        let outgoing_settled = element.outgoing.as_ref().is_some_and(|cell| {
            matches!(
                cell.controller.status(),
                AnimationStatus::Completed | AnimationStatus::Dismissed
            ) && !cell.controller.is_animating()
        });
        if outgoing_settled {
            element.drop_outgoing(&ctx.lifecycle_context());
            outcome = outcome.merge(RebuildOutcome::ContentChanged);
        }

        element.dirty.clear_rebuild();
        outcome
    }
}

/// Install a value-change listener on `animation` that marks `id`
/// **paint-only** dirty in `registry` (ADR-032 / audit H9): the fade
/// alphas are consumed solely in `render()`, so a tick repaints from
/// the retained primitive cache — never recompose/reconcile/layout.
/// Returned handle's drop unsubscribes the listener.
fn subscribe_for_dirty(
    animation: &Arc<dyn Animation<f32>>,
    registry: Arc<DirtyRegistry>,
    id: ElementId,
) -> ListenerHandle {
    animation.add_listener(move || {
        registry.mark_dirty_with_kind(id, crate::component::DirtyKind::Paint);
    })
}

struct OutgoingCell {
    element: ElementNode,
    /// Tween whose endpoints carry the from/to alpha for the fade-out.
    /// Held only so we can keep the `Arc` alive alongside the animation
    /// it backs.
    #[allow(dead_code)]
    tween: Arc<Tween<f32>>,
    controller: AnimationController,
    animation: Arc<dyn Animation<f32>>,
    /// Subscription handle inherited from when this cell was the
    /// `current` half. Drop unregisters the dirty-mark listener.
    _subscription: Option<ListenerHandle>,
    /// Status listener that marks the element rebuild-dirty once when
    /// the fade-out completes, so the reconcile pass that performs the
    /// fade-complete drop actually runs (per-tick marks are paint-only
    /// and never reach rebuild). Drop unregisters it.
    _completion_trigger: Option<ListenerHandle>,
}

/// Backing element for [`AnimatedContent`].
pub struct AnimatedContentElement<Key: Clone + PartialEq + Send + 'static> {
    id: ElementId,
    key: Key,
    current: ElementNode,
    /// Tween whose endpoints carry the visual alpha for the currently
    /// displayed child. `lerp(controller.value())` is the rendered alpha.
    current_tween: Arc<Tween<f32>>,
    /// Controller driving the current child's tween progress.
    /// Constructed in [`Self::on_mount`] once the scheduler is available.
    current_controller: Option<AnimationController>,
    /// Typed animation produced by `current_tween.animate(controller.animation())`.
    current_animation: Option<Arc<dyn Animation<f32>>>,
    /// Listener handle from [`MountContext::observe`] on `Lane::Paint`.
    /// Drop unsubscribes the dirty-mark callback.
    current_subscription: Option<ListenerHandle>,
    outgoing: Option<OutgoingCell>,
    child_bounds: Vec<Rect>,
    animation: AnimationSpec,
    resolved_animation: Option<ResolvedAnimationSpec>,
    /// Captured in [`Self::on_mount`] so we can construct an
    /// [`AnimationController`] for the incoming child during a key-swap
    /// rebuild without re-entering `MountContext`.
    scheduler: Option<Arc<SchedulerBinding>>,
    /// Captured in [`Self::on_mount`] so a key-swap rebuild can hand-
    /// roll a dirty-mark listener for the new incoming animation.
    dirty_registry: Option<Arc<DirtyRegistry>>,
    policy: AnimationPolicy,
    dirty: DirtyFlags,
}

impl<Key: Clone + PartialEq + Send + 'static> AnimatedContentElement<Key> {
    /// Currently displayed alpha for the active child. Returns `1.0`
    /// before [`Self::on_mount`] runs (matching the seeded
    /// `Tween::new(1.0, 1.0)`).
    #[inline]
    fn current_opacity(&self) -> f32 {
        self.current_animation.as_ref().map_or(1.0, |a| a.value())
    }

    /// Deep-unmount and drop the outgoing cell (audit A5).
    ///
    /// The cell is NOT part of [`Element::children`] — the reconciler's
    /// walks never see it — so every site that lets the cell go must
    /// route it through the blessed teardown first
    /// ([`Reconciler::unmount_tree_with_cleanup`]: depth-first
    /// `on_unmount` + state-slot drop + observable unsubscribe per
    /// node). `ElementId`s are never recycled: a wholesale drop leaks
    /// the old content's entire subscription tree for the life of the
    /// process, and every later observable write keeps re-marking the
    /// dead ids dirty. Call sites: the fade-completion drop and the
    /// re-key overwrite in `rebuild`, and [`Lifecycle::on_unmount`].
    fn drop_outgoing(&mut self, ctx: &LifecycleContext) {
        if let Some(mut cell) = self.outgoing.take() {
            Reconciler::unmount_tree_with_cleanup(
                cell.element.as_mut(),
                ctx.state_storage(),
                ctx.runtime(),
            );
        }
    }

    fn apply_resolved_animation_change(&mut self, resolved: Option<ResolvedAnimationSpec>) -> bool {
        if self.resolved_animation == resolved {
            return false;
        }

        let mut restarted = false;
        if self
            .current_controller
            .as_ref()
            .is_some_and(AnimationController::is_animating)
        {
            let current = self.current_opacity();
            self.current_tween.retarget(current, 1.0);
            if let Some(controller) = &self.current_controller {
                match resolved.clone() {
                    Some(animation) => {
                        controller.set_value(0.0);
                        controller.animate_to(1.0, animation);
                    }
                    None => controller.set_value(1.0),
                }
            }
            restarted = true;
        }

        if let Some(cell) = &mut self.outgoing
            && cell.controller.is_animating()
        {
            let current = cell.animation.value();
            cell.tween.retarget(current, 0.0);
            match resolved.clone() {
                Some(animation) => {
                    cell.controller.set_value(0.0);
                    cell.controller.animate_to(1.0, animation);
                }
                None => cell.controller.set_value(1.0),
            }
            restarted = true;
        }

        self.resolved_animation = resolved;
        restarted
    }
}

impl<Key: Clone + PartialEq + Send + 'static> Element for AnimatedContentElement<Key> {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.policy = ctx.animation_policy();
        let resolved_animation = self
            .animation
            .resolve(self.policy, AnimationChannel::Opacity);
        self.apply_resolved_animation_change(resolved_animation);
        let current_size = ctx.layout_child(&mut self.current, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, current_size);
        if let Some(cell) = &mut self.outgoing {
            let _ = ctx.layout_child(&mut cell.element, constraints, true);
        }
        // Container reports the current child's intrinsic size. Callers
        // that want size to tween between outgoing and incoming should
        // wrap this view in `.animated_size(...)` — the AnimatedSize
        // wrapper will observe the size change in its own animator.
        constraints.constrain(current_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if let Some(cell) = &self.outgoing {
            let opacity = cell.animation.value().clamp(0.0, 1.0);
            if opacity > f32::EPSILON {
                let start = ctx.primitive_count();
                cell.element.render(ctx, size);
                ctx.multiply_opacity_from(start, opacity);
            }
        }

        let opacity = self.current_opacity().clamp(0.0, 1.0);
        if opacity > f32::EPSILON {
            let start = ctx.primitive_count();
            self.current.render(ctx, size);
            if (opacity - 1.0).abs() > f32::EPSILON {
                ctx.multiply_opacity_from(start, opacity);
            }
        }
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.current)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.current)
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

impl<Key: Clone + PartialEq + Send + 'static> Lifecycle for AnimatedContentElement<Key> {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        // `current` is exposed through `children_mut()` and is mounted by the
        // framework walk. The outgoing cell is intentionally hidden from that
        // slice while it fades, so it needs the same reconciler-owned deep
        // mount entry point whenever this owner mounts with one retained.
        if let Some(cell) = &mut self.outgoing {
            Reconciler::mount_tree(cell.element.as_mut(), ctx);
        }
        let scheduler = Arc::clone(ctx.scheduler());
        let dirty_registry = ctx.dirty_registry().cloned();

        let controller = AnimationController::new(
            &scheduler,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        let animation: Arc<dyn Animation<f32>> =
            Arc::clone(&self.current_tween).animate(controller.animation());
        // Paint-only subscription (ADR-032 / audit H9): the alpha is
        // consumed solely in `render()`. The outgoing drop is triggered
        // by a status listener at fade completion, not by per-tick
        // rebuilds.
        self.current_subscription = ctx.observe(&animation, crate::frame::Lane::Paint);
        self.current_controller = Some(controller);
        self.current_animation = Some(animation);
        self.scheduler = Some(scheduler);
        self.dirty_registry = dirty_registry;
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        // `current` is exposed through `children_mut()` and has already been
        // deep-unmounted by the framework walk. The outgoing cell is hidden,
        // so this owner must deep-clean it with the reconciler before drop.
        self.drop_outgoing(_ctx);
        self.current_subscription = None;
        self.current_animation = None;
        self.current_controller = None;
        self.scheduler = None;
        self.dirty_registry = None;
    }
}

#[cfg(test)]
mod tests;
