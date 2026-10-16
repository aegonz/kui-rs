//! Animation-driven, closure-based variant of the `shader_effect` view
//! modifier.
//!
//! The shipped [`ShaderEffect`](crate::component::layout::ShaderEffect)
//! takes a fully-materialized [`ShaderUniforms`] value at view-build
//! time. Animating it requires an upstream rebuild that marks the whole
//! subtree rebuild-dirty per tick.
//!
//! `DynamicShaderEffect` is the alternative described in plan review
//! M1: the element observes a set of registered animations directly,
//! and a user closure runs each render to materialize fresh uniforms.
//! Forgetting to wire up a per-tick rebuild trigger — the failure mode
//! of the static path — is impossible by construction, because the
//! `AnimationHandle` issued by the registrar can only be sampled
//! through the closure that the element drives.

use std::marker::PhantomData;
use std::sync::Arc;

use crate::animation::{Animation, ListenerHandle};
use crate::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, InputEvent, Lifecycle, RetainedRemovals, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reconciler::Reconciler;
use crate::render::{RenderContext, ShaderId, ShaderUniforms};

/// Typed token issued by [`ShaderEffectRegistrar`] for an animation
/// registered with a [`DynamicShaderEffect`].
///
/// The handle is the only way to sample an animation's value from
/// inside the uniforms closure. Because the element owns the
/// observation lifecycle for every animation reachable through a
/// handle, the user can neither leak listeners nor forget to subscribe
/// to per-tick updates — the two failure modes the static
/// [`ShaderEffect`](crate::component::layout::ShaderEffect) modifier
/// leaves to the caller.
///
/// Parameterized on the value type so the API can extend to `Vec2`,
/// `Vec4`, etc. without breaking existing call sites; v1 supports
/// `f64` only.
pub struct AnimationHandle<T = f64> {
    index: usize,
    _phantom: PhantomData<fn() -> T>,
}

impl<T> Clone for AnimationHandle<T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for AnimationHandle<T> {}

impl<T> std::fmt::Debug for AnimationHandle<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnimationHandle")
            .field("index", &self.index)
            .finish()
    }
}

/// Live values available to a [`DynamicShaderEffect`] uniforms
/// closure.
///
/// Exposes the element's current layout `size` (and a zero-origin
/// `bounds` derived from it) plus typed access to each registered
/// animation's *current* sampled value.
pub struct UniformContext<'a> {
    size: Size,
    f64_values: &'a [f64],
}

impl UniformContext<'_> {
    /// Layout size of the shader-effect subtree this frame.
    #[inline]
    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    /// Zero-origin bounds of the subtree this frame.
    #[inline]
    #[must_use]
    pub fn bounds(&self) -> Rect {
        Rect::new(Point::ZERO, self.size)
    }

    /// Sampled value of an animation previously registered via
    /// [`ShaderEffectRegistrar::add_animation`].
    #[inline]
    #[must_use]
    pub fn animation_value(&self, handle: AnimationHandle<f64>) -> f64 {
        self.f64_values[handle.index]
    }

    /// `f32`-narrowed convenience for the common case of feeding an
    /// animation value into a `Float` uniform. Equivalent to
    /// `self.animation_value(handle) as f32`.
    #[inline]
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn float(&self, handle: AnimationHandle<f64>) -> f32 {
        self.f64_values[handle.index] as f32
    }
}

/// Registrar passed to a [`DynamicShaderEffect`] setup closure.
///
/// Used to register animations and obtain [`AnimationHandle`] tokens
/// captured by the returned uniforms closure.
#[derive(Default)]
pub struct ShaderEffectRegistrar {
    f64_animations: Vec<Arc<dyn Animation<f64>>>,
}

impl ShaderEffectRegistrar {
    /// Register an `f64` animation and return a typed handle for it.
    ///
    /// The element observes the animation on mount and marks itself on
    /// the Paint lane whenever its value changes, so each tick repaints
    /// without a rebuild. The handle can be sampled inside the uniforms
    /// closure via [`UniformContext::animation_value`].
    pub fn add_animation(&mut self, animation: Arc<dyn Animation<f64>>) -> AnimationHandle<f64> {
        let index = self.f64_animations.len();
        self.f64_animations.push(animation);
        AnimationHandle {
            index,
            _phantom: PhantomData,
        }
    }
}

/// Boxed-Fn alias for the uniforms closure produced by a
/// [`DynamicShaderEffect`] setup closure.
pub type UniformsFn = dyn Fn(&UniformContext<'_>) -> ShaderUniforms + Send + Sync + 'static;

/// View that runs a registered effect-flavor shader over a subtree,
/// with per-frame uniform values produced by a closure that can sample
/// layout size and animation values.
///
/// Use via [`ViewExt::shader_effect_dynamic`](crate::component::ViewExt::shader_effect_dynamic).
pub struct DynamicShaderEffect<Content> {
    content: Content,
    shader_id: ShaderId,
    animations: Vec<Arc<dyn Animation<f64>>>,
    uniforms_fn: Arc<UniformsFn>,
}

impl<Content: View> DynamicShaderEffect<Content> {
    /// Create a dynamic shader-effect view. The `configure` closure
    /// receives a [`ShaderEffectRegistrar`] for issuing handles and
    /// returns the per-frame uniforms closure — no `Box::new` at the
    /// call site; boxing happens internally so the user only writes
    /// `move |ctx| { … }`.
    pub fn new<Configure, F>(content: Content, shader_id: ShaderId, configure: Configure) -> Self
    where
        Configure: FnOnce(&mut ShaderEffectRegistrar) -> F,
        F: Fn(&UniformContext<'_>) -> ShaderUniforms + Send + Sync + 'static,
    {
        let mut registrar = ShaderEffectRegistrar::default();
        let uniforms_fn = configure(&mut registrar);
        Self {
            content,
            shader_id,
            animations: registrar.f64_animations,
            uniforms_fn: Arc::new(uniforms_fn),
        }
    }
}

impl<Content: View> View for DynamicShaderEffect<Content> {
    type Element = DynamicShaderEffectElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        DynamicShaderEffectElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            shader_id: self.shader_id,
            animations: self.animations.clone(),
            uniforms_fn: Arc::clone(&self.uniforms_fn),
            subscriptions: Vec::new(),
            retained: RetainedRemovals::default(),
            current_size: Size::ZERO,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): shader/uniform retargets
    /// are content-level; the child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let mut changed = element.shader_id != self.shader_id;
        element.shader_id = self.shader_id;

        let animations_changed = element.animations.len() != self.animations.len()
            || element
                .animations
                .iter()
                .zip(self.animations.iter())
                .any(|(a, b)| !Arc::ptr_eq(a, b));
        if animations_changed {
            element.animations = self.animations.clone();
            element.subscriptions.clear();
            changed = true;
        }

        if !Arc::ptr_eq(&element.uniforms_fn, &self.uniforms_fn) {
            element.uniforms_fn = Arc::clone(&self.uniforms_fn);
            changed = true;
        }

        element.dirty.clear_rebuild();
        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx);
        let child_outcome = if matched {
            child_outcome
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.content, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };
        let own = if changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`DynamicShaderEffect`].
pub struct DynamicShaderEffectElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Vec<Rect>,
    shader_id: ShaderId,
    animations: Vec<Arc<dyn Animation<f64>>>,
    uniforms_fn: Arc<UniformsFn>,
    /// Listener handles from [`MountContext::observe`]. Drop
    /// unsubscribes — kept here so the subscription survives across
    /// rebuilds.
    subscriptions: Vec<ListenerHandle>,
    retained: RetainedRemovals,
    /// Latest layout size, captured during `layout_children`. The
    /// uniforms closure reads it through
    /// [`UniformContext::size`] at render time so closures can drive
    /// resolution-dependent shaders without threading the size
    /// through the parent.
    current_size: Size,
    dirty: DirtyFlags,
}

impl DynamicShaderEffectElement {
    fn subscribe_all(&mut self, ctx: &mut MountContext) {
        self.subscriptions = self
            .animations
            .iter()
            // The uniforms closure runs at render, so a tick only needs a
            // repaint (ADR-046 decision 24).
            .filter_map(|anim| ctx.observe(anim, crate::frame::Lane::Paint))
            .collect();
    }
}

impl Element for DynamicShaderEffectElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward our constraints to the child, adopt its
        // size, and record the child's full-bleed local bounds. `current_size`
        // (read by the uniforms closure at render) is the child's size.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.current_size = child_size;
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let f64_values: Vec<f64> = self.animations.iter().map(|a| a.value()).collect();
        let uctx = UniformContext {
            size,
            f64_values: &f64_values,
        };
        let uniforms = (self.uniforms_fn)(&uctx);
        ctx.with_shader_effect(self.shader_id, uniforms, |ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render(ctx, size);
        });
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
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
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

impl EventHandler for DynamicShaderEffectElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl Lifecycle for DynamicShaderEffectElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.subscribe_all(ctx);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.subscriptions.clear();
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{AnimationClock, AnimationController, FakeAnimationClock};
    use crate::scheduler::SchedulerBinding;
    use std::time::Instant;

    fn test_scheduler() -> Arc<SchedulerBinding> {
        let tx = crate::app::wake::WakeSlot::new();
        let clock = Arc::new(FakeAnimationClock::new(Instant::now()));
        SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx)
    }

    #[test]
    fn registrar_issues_sequential_handles_indexed_by_registration_order() {
        let scheduler = test_scheduler();
        let a = AnimationController::new(
            &scheduler,
            crate::frame::Lane::Layout,
            crate::frame::Activity::Essential,
        );
        let b = AnimationController::new(
            &scheduler,
            crate::frame::Lane::Layout,
            crate::frame::Activity::Essential,
        );
        a.set_value(0.25);
        b.set_value(0.75);

        let mut reg = ShaderEffectRegistrar::default();
        let ha = reg.add_animation(a.animation());
        let hb = reg.add_animation(b.animation());

        assert_eq!(ha.index, 0);
        assert_eq!(hb.index, 1);
        assert_eq!(reg.f64_animations.len(), 2);

        // UniformContext::animation_value reads through the indexed
        // slice, so a closure built against `ha`/`hb` always sees the
        // right slot — even if the registrar re-orders internally.
        let values: Vec<f64> = reg.f64_animations.iter().map(|a| a.value()).collect();
        let ctx = UniformContext {
            size: Size::new(10.0, 20.0),
            f64_values: &values,
        };
        assert!((ctx.animation_value(ha) - 0.25).abs() < 1e-9);
        assert!((ctx.animation_value(hb) - 0.75).abs() < 1e-9);
        assert_eq!(ctx.size(), Size::new(10.0, 20.0));
        assert_eq!(ctx.bounds(), Rect::new(Point::ZERO, Size::new(10.0, 20.0)));
    }

    #[test]
    fn animation_handle_is_copy_and_can_be_captured_by_closure() {
        let scheduler = test_scheduler();
        let a = AnimationController::new(
            &scheduler,
            crate::frame::Lane::Layout,
            crate::frame::Activity::Essential,
        );
        a.set_value(0.5);

        let mut reg = ShaderEffectRegistrar::default();
        let handle = reg.add_animation(a.animation());

        // Closures need `Copy` handles since they capture by value and
        // run repeatedly. Use the handle twice to prove it survives the
        // first move.
        let _h1 = handle;
        let _h2 = handle;
        let values = vec![a.value()];
        let ctx = UniformContext {
            size: Size::ZERO,
            f64_values: &values,
        };
        assert!((ctx.animation_value(handle) - 0.5).abs() < 1e-9);
    }
}
