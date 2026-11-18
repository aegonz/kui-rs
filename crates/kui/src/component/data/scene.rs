//! Scene scoping primitives.

use std::sync::Arc;

use parking_lot::RwLock;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    AnyElement, AnyView, CommandProvider, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Flexibility, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::scene::SceneId;
use crate::state::StateStorage;

/// Mounts one stable scene subtree.
///
/// `SceneScope` is the general scene boundary for multi-scene windows. Every
/// mounted scope has an explicit [`SceneId`] used for scene-scoped command
/// routing. Reactive scene content belongs in an explicit inner
/// [`Reactive::scope`](crate::component::data::Reactive::scope), keeping
/// dependency ownership at the narrowest dynamic subtree.
pub struct SceneScope<F> {
    scene_id: SceneId,
    factory: F,
}

/// Scene boundary backed directly by one retained child description.
pub struct StaticSceneScope<V> {
    scene_id: SceneId,
    child: V,
}

impl SceneScope<()> {
    /// Create a stable scene boundary from a static child description.
    #[must_use]
    pub fn child<V>(scene_id: impl Into<SceneId>, child: V) -> StaticSceneScope<V>
    where
        V: View,
    {
        StaticSceneScope {
            scene_id: scene_id.into(),
            child,
        }
    }
}

impl<F> SceneScope<F>
where
    F: Fn() -> Box<dyn AnyView> + Send + 'static,
{
    /// Create a stable mounted scene boundary.
    #[must_use]
    pub fn new(scene_id: impl Into<SceneId>, factory: F) -> Self {
        Self {
            scene_id: scene_id.into(),
            factory,
        }
    }
}

impl<F> View for SceneScope<F>
where
    F: Fn() -> Box<dyn AnyView> + Send + 'static,
{
    type Element = SceneScopeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let scope_element_id = ElementId::new();
        let view = (self.factory)();
        SceneScopeElement::new(self.scene_id.clone(), scope_element_id, false, view, ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): a scene-id switch replaces
    /// the whole subtree (structural); otherwise the active scene's
    /// outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        element.state_storage = ctx.state_storage().cloned();
        let boundary_outcome = element.set_auto_activate(false);
        // Reuse the cached boxed view when both (a) the scene id is
        // unchanged AND (b) the scope itself wasn't directly dirtied
        // (its `needs_rebuild` flag is false — only descendants are
        // dirty). When `needs_rebuild` is set, this boundary description was
        // explicitly invalidated and we must re-invoke the context-free
        // factory; reusing the cached box would discard fresh child props.
        // Pure-descendant-dirty walks ride the dirty
        // path through us without touching the factory.
        let self_dirty = element.dirty.rebuild_needed();
        let outcome = if element.scene_id != self.scene_id {
            let scope_element_id = ElementId::new();
            let view = (self.factory)();
            element.replace_scene(self.scene_id.clone(), scope_element_id, view.as_ref(), ctx);
            element.cached_view = Some((self.scene_id.clone(), view));
            RebuildOutcome::StructureChanged
        } else if !self_dirty
            && let Some(cached) = element.take_cached_view_if_matches(&self.scene_id)
        {
            // Cache hit + no self-dirty: skip the factory closure.
            let outcome =
                element.rebuild_scene(cached.1.as_ref(), ctx, /* factory_ran */ false);
            element.cached_view = Some(cached);
            outcome
        } else {
            // Self-dirty (or no cache): re-invoke the factory.
            let view = (self.factory)();
            let outcome = element.rebuild_scene(view.as_ref(), ctx, /* factory_ran */ true);
            element.cached_view = Some((self.scene_id.clone(), view));
            outcome
        };
        element.dirty.clear_rebuild();
        outcome.merge(boundary_outcome)
    }
}

impl<V> View for StaticSceneScope<V>
where
    V: View,
{
    type Element = SceneScopeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        SceneScopeElement::new_static(self.scene_id.clone(), ElementId::new(), &self.child, ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        element.state_storage = ctx.state_storage().cloned();
        let boundary_outcome = element.set_auto_activate(false);
        let outcome = if element.scene_id != self.scene_id {
            element.replace_scene(self.scene_id.clone(), ElementId::new(), &self.child, ctx);
            RebuildOutcome::StructureChanged
        } else {
            element.rebuild_scene(&self.child, ctx, element.dirty.rebuild_needed())
        };
        element.cached_view = None;
        element.dirty.clear_rebuild();
        outcome.merge(boundary_outcome)
    }
}

/// Switches between one active scene at a time.
///
/// `SceneSwitch` is for unrelated root modes such as login, workspace,
/// onboarding, and fatal-error
/// screens. When the active [`SceneId`] changes, the previous scene subtree and
/// scene-local state are removed.
pub struct SceneSwitch<F> {
    active_scene_id: SceneId,
    factory: F,
}

impl<F> SceneSwitch<F>
where
    F: Fn(&SceneId) -> Box<dyn AnyView> + Send + 'static,
{
    /// Create a keyed scene switcher.
    #[must_use]
    pub fn new(active_scene_id: impl Into<SceneId>, factory: F) -> Self {
        Self {
            active_scene_id: active_scene_id.into(),
            factory,
        }
    }
}

impl<F> View for SceneSwitch<F>
where
    F: Fn(&SceneId) -> Box<dyn AnyView> + Send + 'static,
{
    type Element = SceneSwitchElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let scope_element_id = ElementId::new();
        let view = (self.factory)(&self.active_scene_id);
        SceneScopeElement::new(
            self.active_scene_id.clone(),
            scope_element_id,
            true,
            view,
            ctx,
        )
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): a scene switch replaces the
    /// whole subtree (structural); otherwise the active scene's outcome
    /// passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        element.state_storage = ctx.state_storage().cloned();
        let boundary_outcome = element.set_auto_activate(true);
        // Same caching semantics as `SceneScope::rebuild` — see that
        // method for the rationale on `self_dirty`-gated cache reuse.
        let self_dirty = element.dirty.rebuild_needed();
        let outcome = if element.scene_id != self.active_scene_id {
            let scope_element_id = ElementId::new();
            let view = (self.factory)(&self.active_scene_id);
            element.replace_scene(
                self.active_scene_id.clone(),
                scope_element_id,
                view.as_ref(),
                ctx,
            );
            element.cached_view = Some((self.active_scene_id.clone(), view));
            RebuildOutcome::StructureChanged
        } else if !self_dirty
            && let Some(cached) = element.take_cached_view_if_matches(&self.active_scene_id)
        {
            // Cache hit + no self-dirty: skip the factory closure.
            let outcome =
                element.rebuild_scene(cached.1.as_ref(), ctx, /* factory_ran */ false);
            element.cached_view = Some(cached);
            outcome
        } else {
            let view = (self.factory)(&self.active_scene_id);
            let outcome = element.rebuild_scene(view.as_ref(), ctx, /* factory_ran */ true);
            element.cached_view = Some((self.active_scene_id.clone(), view));
            outcome
        };
        element.dirty.clear_rebuild();
        outcome.merge(boundary_outcome)
    }
}

/// Element backing for [`SceneScope`].
pub struct SceneScopeElement {
    scene_id: SceneId,
    scope_element_id: ElementId,
    auto_activate: bool,
    active: Vec<ElementNode>,
    active_bounds: Rect,
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    dirty: DirtyFlags,
    /// Most recently built child view, keyed on the scene id that
    /// produced it. Reused across rebuilds while the scene id stays
    /// constant — the factory closure is skipped on cache hit, which
    /// avoids the `Box::new(AnyView)` allocation user closures perform
    /// every time they're invoked (dhat #5 attributes ~113 + ~88 = ~201
    /// allocs/frame combined to these two sites on
    /// `chart_replay_spy_baseline`).
    ///
    /// Invalidated whenever the scene id changes — the new scene's
    /// factory closure is invoked once, the box is stored back here,
    /// and subsequent rebuilds with the same id reuse it.
    cached_view: Option<(SceneId, Box<dyn AnyView>)>,
}

/// Element backing for [`SceneSwitch`].
pub type SceneSwitchElement = SceneScopeElement;

impl SceneScopeElement {
    fn set_auto_activate(&mut self, auto_activate: bool) -> crate::component::RebuildOutcome {
        if self.auto_activate == auto_activate {
            return crate::component::RebuildOutcome::NoChange;
        }
        self.auto_activate = auto_activate;
        crate::component::RebuildOutcome::StructureChanged
    }

    fn new(
        scene_id: SceneId,
        scope_element_id: ElementId,
        auto_activate: bool,
        view: Box<dyn AnyView>,
        ctx: &mut BuildContext,
    ) -> Self {
        let active = vec![build_scene_element(view.as_ref(), ctx)];
        Self {
            scene_id: scene_id.clone(),
            scope_element_id,
            auto_activate,
            active,
            active_bounds: Rect::ZERO,
            state_storage: ctx.state_storage().cloned(),
            dirty: DirtyFlags::needs_rebuild(),
            cached_view: Some((scene_id, view)),
        }
    }

    fn new_static(
        scene_id: SceneId,
        scope_element_id: ElementId,
        view: &dyn AnyView,
        ctx: &mut BuildContext,
    ) -> Self {
        Self {
            scene_id,
            scope_element_id,
            auto_activate: false,
            active: vec![build_scene_element(view, ctx)],
            active_bounds: Rect::ZERO,
            state_storage: ctx.state_storage().cloned(),
            dirty: DirtyFlags::needs_rebuild(),
            cached_view: None,
        }
    }

    /// Return the public scene id for this mounted scope.
    #[must_use]
    pub fn scene_id(&self) -> &SceneId {
        &self.scene_id
    }

    /// Return this retained scene boundary's element id.
    #[must_use]
    pub fn scope_element_id(&self) -> ElementId {
        self.scope_element_id
    }

    /// Take the cached view if it was built for `scene_id`. Returns
    /// `None` if the cache is empty or keyed to a different scene id;
    /// in that case the caller must invoke the scene factory itself.
    fn take_cached_view_if_matches(
        &mut self,
        scene_id: &SceneId,
    ) -> Option<(SceneId, Box<dyn AnyView>)> {
        match self.cached_view.as_ref() {
            Some((cached_id, _)) if cached_id == scene_id => self.cached_view.take(),
            _ => None,
        }
    }

    fn active(&self) -> Option<&dyn AnyElement> {
        self.active.first().map(ElementNode::as_element)
    }

    fn active_mut(&mut self) -> Option<&mut dyn AnyElement> {
        self.active.first_mut().map(ElementNode::as_element_mut)
    }

    fn replace_scene(
        &mut self,
        scene_id: SceneId,
        scope_element_id: ElementId,
        view: &dyn AnyView,
        ctx: &mut BuildContext,
    ) {
        let old_scope_element_id = self.scope_element_id;
        if let Some(mut old) = self.active.pop() {
            let lifecycle_ctx = ctx.lifecycle_context();
            Reconciler::unmount_tree_with_cleanup(
                old.as_mut(),
                self.state_storage.as_ref(),
                lifecycle_ctx.runtime(),
            );
        }
        cleanup_state_for_id(old_scope_element_id, self.state_storage.as_ref());

        self.scope_element_id = scope_element_id;
        self.active.push(build_scene_element(view, ctx));
        self.scene_id = scene_id;
    }

    fn rebuild_scene(
        &mut self,
        view: &dyn AnyView,
        ctx: &mut BuildContext,
        factory_ran: bool,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        if self.active.is_empty() {
            self.active.push(build_scene_element(view, ctx));
            return RebuildOutcome::StructureChanged;
        }

        if factory_ran {
            // The scene factory just ran and may have changed child props
            // because of scene-local state. Force child reconciliation
            // instead of letting dirty-skip preserve a stale subtree.
            //
            // On the CACHED path (audit H6) the view is the very one the
            // tree was last reconciled against, so normal per-element
            // dirty flags suffice: the walk reaches the dirty descendants
            // and dirty-skips their clean siblings. Force-marking here
            // made one dirty leaf under a clean scope re-diff the whole
            // subtree per write.
            Reconciler::mark_tree_dirty(self.active[0].as_mut());
        }

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(view, self.active[0].as_mut(), ctx);
        if type_matched {
            child_outcome
        } else {
            let mut new_child = view.build_any(ctx);
            let _ = Reconciler::reconcile_any(view, new_child.as_mut(), ctx);
            let mut old = std::mem::replace(&mut self.active[0], new_child);
            let lifecycle_ctx = ctx.lifecycle_context();
            Reconciler::unmount_tree_with_cleanup(
                old.as_mut(),
                self.state_storage.as_ref(),
                lifecycle_ctx.runtime(),
            );
            RebuildOutcome::StructureChanged
        }
    }
}

impl Element for SceneScopeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass transparent boundary: lay out the one active scene
        // child under the incoming constraints (the owner caches it) and
        // record its LOCAL bounds at the origin. Old `layout_children`
        // stored the full extent at (0,0); the child's measured size is
        // that extent in the single-pass model.
        let Some(active) = self.active.first_mut() else {
            self.active_bounds = Rect::ZERO;
            return constraints.constrain(Size::ZERO);
        };
        let size = ctx.layout_child(active, constraints, true);
        self.active_bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if let Some(active) = self.active() {
            active.render(ctx, size);
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.active
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.active
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        if self.active.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&self.active_bounds)
        }
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.scope_element_id
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn flexibility(&self) -> Flexibility {
        self.active()
            .map_or(Flexibility::Fixed, AnyElement::flexibility)
    }
}

impl CommandProvider for SceneScopeElement {
    fn scene_scope_id(&self) -> Option<SceneId> {
        Some(self.scene_id.clone())
    }

    fn scene_activation_id(&self) -> Option<SceneId> {
        self.auto_activate.then(|| self.scene_id.clone())
    }
}

fn build_scene_element(view: &dyn AnyView, ctx: &mut BuildContext) -> ElementNode {
    let mut element = view.build_any(ctx);
    let _ = Reconciler::reconcile_any(view, element.as_mut(), ctx);
    element
}

fn cleanup_state_for_id(id: ElementId, storage: Option<&Arc<RwLock<StateStorage>>>) {
    if let Some(storage) = storage {
        storage.write().remove_element(id);
    }
}

impl EventHandler for SceneScopeElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.active_mut().map_or(EventOutcome::ignored(), |active| {
            active.on_event(event, ctx, bounds)
        })
    }
}
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::component::data::{DynView, Reactive};
    use crate::component::traits::Lifecycle;
    use crate::component::{BuildContext, Empty, TextView};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::lifecycle::{LifecycleContext, MountContext};
    use crate::reactive::{DirtyRegistry, ReactiveContext};
    use crate::render::Primitive;
    use crate::state::{Binding, StateStorage};

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn test_mount_context(
        runtime: &tokio::runtime::Runtime,
        scheduler: Arc<crate::scheduler::SchedulerBinding>,
    ) -> MountContext {
        MountContext::new(runtime.handle().clone(), scheduler)
    }

    fn test_context(
        env: &Environment,
    ) -> (
        BuildContext<'_>,
        Arc<DirtyRegistry>,
        Arc<RwLock<StateStorage>>,
        Arc<crate::scheduler::SchedulerBinding>,
    ) {
        let h = crate::test_redraw::test_redraw_harness();
        (
            BuildContext::with_state_support(
                env,
                h.registry.clone(),
                h.storage.clone(),
                h.signal.clone(),
            ),
            h.registry,
            h.storage,
            h.scheduler,
        )
    }

    fn render_text(element: &mut dyn AnyElement, env: &Environment) -> Vec<String> {
        // layout-v2: single-pass layout positions children; no separate
        // layout_children pass.
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, env, &transaction);
        let size = element.layout(
            BoxConstraints::loose(Size::new(200.0, 100.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();
        element.render(&mut render_ctx, size);
        collect_text(render_ctx.into_primitives().as_slice())
    }

    fn collect_text(primitives: &[Primitive]) -> Vec<String> {
        let mut text = Vec::new();
        for primitive in primitives {
            match primitive {
                Primitive::Text(text_primitive) => text.push(text_primitive.content.to_string()),
                Primitive::Group(group) => text.extend(collect_text(&group.primitives)),
                _ => {}
            }
        }
        text
    }

    #[test]
    fn scene_elements_expose_scene_identity() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);

        let scope = SceneScope::new("workspace", || Box::new(TextView::new("scope")));
        let scope_element = scope.build(&mut build_ctx);
        let scope_element_id = scope_element.scope_element_id();

        assert_eq!(scope_element.scene_id().as_str(), "workspace");
        assert_eq!(Element::element_id(&scope_element), scope_element_id);
        assert_eq!(
            CommandProvider::scene_scope_id(&scope_element)
                .as_ref()
                .map(SceneId::as_str),
            Some("workspace")
        );
        assert_eq!(CommandProvider::scene_activation_id(&scope_element), None);

        let switch = SceneSwitch::new("login", |_scene| Box::new(TextView::new("switch")));
        let switch_element = switch.build(&mut build_ctx);

        assert_eq!(switch_element.scene_id().as_str(), "login");
        assert_eq!(
            CommandProvider::scene_activation_id(&switch_element)
                .as_ref()
                .map(SceneId::as_str),
            Some("login")
        );
    }

    #[test]
    fn scene_scope_accepts_a_static_child_without_a_factory() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);
        let scope = SceneScope::child("workspace", TextView::new("static child"));
        let mut element = scope.build(&mut build_ctx);

        assert_eq!(element.scene_id().as_str(), "workspace");
        assert_eq!(render_text(&mut element, &env), vec!["static child"]);
    }

    #[test]
    fn dyn_view_scope_to_switch_updates_scene_activation_for_same_scene_id() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);
        let mut element = DynView::new(Box::new(SceneScope::new("workspace", || {
            Box::new(TextView::new("scope"))
        })) as Box<dyn AnyView>)
        .build(&mut build_ctx);

        assert_eq!(
            Element::children(&element)[0].scene_activation_id(),
            None,
            "a stable scene scope must not auto-activate its scene",
        );

        let switched = DynView::new(Box::new(SceneSwitch::new("workspace", |_scene| {
            Box::new(TextView::new("switch"))
        })) as Box<dyn AnyView>);
        assert_eq!(
            switched.rebuild_outcome(&mut element, &mut build_ctx),
            crate::component::RebuildOutcome::StructureChanged,
            "changing boundary semantics changes command-routing topology",
        );
        assert_eq!(
            Element::children(&element)[0]
                .scene_activation_id()
                .as_ref()
                .map(SceneId::as_str),
            Some("workspace"),
        );
    }

    #[test]
    fn dyn_view_switch_to_static_scope_clears_scene_activation_for_same_scene_id() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);
        let mut element = DynView::new(Box::new(SceneSwitch::new("workspace", |_scene| {
            Box::new(TextView::new("switch"))
        })) as Box<dyn AnyView>)
        .build(&mut build_ctx);

        assert!(
            Element::children(&element)[0]
                .scene_activation_id()
                .is_some()
        );

        let scoped = DynView::new(
            Box::new(SceneScope::child("workspace", TextView::new("scope"))) as Box<dyn AnyView>,
        );
        assert_eq!(
            scoped.rebuild_outcome(&mut element, &mut build_ctx),
            crate::component::RebuildOutcome::StructureChanged,
            "changing boundary semantics changes command-routing topology",
        );
        assert_eq!(Element::children(&element)[0].scene_activation_id(), None);
    }

    #[test]
    fn scene_switch_builds_only_the_active_scene() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, tx) = test_context(&env);
        let runtime = test_runtime();
        let mut mount_ctx = test_mount_context(&runtime, tx);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_for_view = calls.clone();

        let view = SceneSwitch::new("login", move |scene| {
            calls_for_view.lock().unwrap().push(scene.clone());
            Box::new(TextView::new(scene.as_str()))
        });

        let mut reconciler = Reconciler::for_test_only();
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);

        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .all(|scene| scene == &SceneId::new("login"))
        );
    }

    #[test]
    fn same_scene_scope_preserves_scene_local_binding_state() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, tx) = test_context(&env);
        let runtime = test_runtime();
        let mut mount_ctx = test_mount_context(&runtime, tx);
        let binding = Arc::new(Mutex::new(None::<Binding<String>>));
        let binding_for_view = binding.clone();

        let view = SceneScope::new("workspace", move || {
            let binding_for_scope = binding_for_view.clone();
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let value = ctx.state(0, || "initial".to_string());
                *binding_for_scope.lock().unwrap() = Some(value.clone());
                TextView::new(ctx.read(&value).unwrap_or_default())
            }))
        });
        let mut reconciler = Reconciler::for_test_only();
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);

        binding
            .lock()
            .unwrap()
            .clone()
            .expect("binding should be captured")
            .set("edited".to_string());

        let view = SceneScope::new("workspace", {
            let binding_for_view = binding.clone();
            move || {
                let binding_for_scope = binding_for_view.clone();
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let value = ctx.state(0, || "initial".to_string());
                    *binding_for_scope.lock().unwrap() = Some(value.clone());
                    TextView::new(ctx.read(&value).unwrap_or_default())
                }))
            }
        });
        assert!(reconciler.reconcile_with_reactive_roots(
            &view,
            &mut build_ctx,
            &mut mount_ctx,
            &mut []
        ));

        let text = render_text(reconciler.root_mut().unwrap(), &env);
        assert!(text.contains(&"edited".to_string()));
    }

    #[test]
    fn scene_scope_replaces_scene_local_state_when_scene_id_changes() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, tx) = test_context(&env);
        let runtime = test_runtime();
        let mut mount_ctx = test_mount_context(&runtime, tx);
        let binding = Arc::new(Mutex::new(None::<Binding<String>>));
        let make_view = |scene: &'static str, binding: Arc<Mutex<Option<Binding<String>>>>| {
            SceneScope::new(scene, move || {
                let binding_for_scope = binding.clone();
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let value = ctx.state(0, || format!("{scene}-initial"));
                    *binding_for_scope.lock().unwrap() = Some(value.clone());
                    TextView::new(ctx.read(&value).unwrap_or_default())
                }))
            })
        };
        let mut reconciler = Reconciler::for_test_only();

        let view = make_view("workspace", binding.clone());
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);
        binding
            .lock()
            .unwrap()
            .clone()
            .expect("binding should be captured")
            .set("edited".to_string());

        let view = make_view("inspector", binding);
        reconciler.force_full_tree_reconcile();
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);

        let text = render_text(reconciler.root_mut().unwrap(), &env);
        assert!(text.contains(&"inspector-initial".to_string()));
    }

    #[test]
    fn scene_scope_replaces_active_child_when_factory_type_changes() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, tx) = test_context(&env);
        let runtime = test_runtime();
        let mut mount_ctx = test_mount_context(&runtime, tx);
        let show_empty = Arc::new(AtomicBool::new(false));
        let show_empty_for_view = show_empty.clone();
        let view = SceneScope::new("workspace", move || {
            let child: Box<dyn AnyView> = if show_empty_for_view.load(Ordering::SeqCst) {
                Box::new(Empty)
            } else {
                Box::new(TextView::new("visible"))
            };
            child
        });
        let mut reconciler = Reconciler::for_test_only();

        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);
        assert!(render_text(reconciler.root_mut().unwrap(), &env).contains(&"visible".to_string()));

        show_empty.store(true, Ordering::SeqCst);
        reconciler.force_full_tree_reconcile();
        assert!(reconciler.reconcile_with_reactive_roots(
            &view,
            &mut build_ctx,
            &mut mount_ctx,
            &mut []
        ));
        assert!(render_text(reconciler.root_mut().unwrap(), &env).is_empty());
    }

    #[test]
    fn scene_switch_resets_scene_local_state_when_scene_id_changes() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, tx) = test_context(&env);
        let runtime = test_runtime();
        let mut mount_ctx = test_mount_context(&runtime, tx);
        let binding = Arc::new(Mutex::new(None::<Binding<String>>));
        let make_view = |scene: &'static str, binding: Arc<Mutex<Option<Binding<String>>>>| {
            SceneSwitch::new(scene, move |scene| {
                let scene = scene.clone();
                let binding_for_scope = binding.clone();
                Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let value = ctx.state(0, || format!("{scene}-initial"));
                    *binding_for_scope.lock().unwrap() = Some(value.clone());
                    TextView::new(ctx.read(&value).unwrap_or_default())
                }))
            })
        };
        let mut reconciler = Reconciler::for_test_only();

        let view = make_view("login", binding.clone());
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);
        binding
            .lock()
            .unwrap()
            .clone()
            .expect("binding should be captured")
            .set("edited".to_string());

        let view = make_view("workspace", binding.clone());
        reconciler.force_full_tree_reconcile();
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);
        let view = make_view("login", binding);
        reconciler.force_full_tree_reconcile();
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);

        let text = render_text(reconciler.root_mut().unwrap(), &env);
        assert!(text.contains(&"login-initial".to_string()));
    }

    #[test]
    fn scene_switch_unmounts_the_previous_scene() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, tx) = test_context(&env);
        let runtime = test_runtime();
        let mut mount_ctx = test_mount_context(&runtime, tx);
        let unmount_count = Arc::new(AtomicU32::new(0));
        let count_for_view = unmount_count.clone();

        let view = SceneSwitch::new("login", move |_scene| {
            Box::new(TrackedView {
                unmount_count: count_for_view.clone(),
            })
        });
        let mut reconciler = Reconciler::for_test_only();
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);

        let view = SceneSwitch::new("workspace", {
            let unmount_count = unmount_count.clone();
            move |_scene| {
                Box::new(TrackedView {
                    unmount_count: unmount_count.clone(),
                })
            }
        });
        reconciler.force_full_tree_reconcile();
        reconciler.reconcile_with_reactive_roots(&view, &mut build_ctx, &mut mount_ctx, &mut []);

        assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
    }

    struct TrackedView {
        unmount_count: Arc<AtomicU32>,
    }

    struct TrackedElement {
        unmount_count: Arc<AtomicU32>,
        id: ElementId,
    }

    impl View for TrackedView {
        type Element = TrackedElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackedElement {
                unmount_count: self.unmount_count.clone(),
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for TrackedElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
            Some(self)
        }

        fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }
    impl Lifecycle for TrackedElement {
        fn on_unmount(&mut self, _ctx: &LifecycleContext) {
            self.unmount_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Regression coverage for the scene-id-keyed view cache.
    ///
    /// `SceneScope::rebuild` reuses its cached `Box<dyn AnyView>` when
    /// the scene id is unchanged AND the scope itself wasn't directly
    /// dirtied (only descendant subtrees were). Pure-descendant-dirty
    /// walks now ride through the scope without invoking the user's
    /// factory closure — eliminating the `Box::new(AnyView)` allocation
    /// the factory performs every time it's called.
    ///
    /// On `chart_replay_spy_baseline`, dhat attributed ~113.5 allocs/
    /// frame to `build_switch_view` and ~88.1 allocs/frame to
    /// the former dependency-owning scene factory combined; the cache
    /// work targeted that ~201 alloc/frame total.
    ///
    /// The test counts factory invocations across 100 rebuild passes
    /// where the scope is clean but a descendant claims to be dirty
    /// (forcing the reconciler to walk through). Pre-fix the factory
    /// ran 100 times; post-fix it runs 0.
    #[test]
    fn scene_scope_skips_factory_on_pure_descendant_dirty_walks() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);
        let calls = Arc::new(AtomicU32::new(0));
        let calls_for_view = calls.clone();

        let view = SceneScope::new("workspace", move || {
            calls_for_view.fetch_add(1, Ordering::SeqCst);
            Box::new(TextView::new("ok"))
        });

        // Initial build invokes the factory exactly once.
        let mut element = view.build(&mut build_ctx);
        let baseline = calls.load(Ordering::SeqCst);
        assert_eq!(baseline, 1, "build() should invoke factory once");

        // `SceneScopeElement::new` constructs with `DirtyFlags::needs_rebuild()`,
        // so the first rebuild must run to clear the self-dirty bit. After
        // that flush, subsequent rebuilds with only descendant-dirty must hit
        // the cache and skip the factory.
        view.rebuild(&mut element, &mut build_ctx);

        let after_first_rebuild = calls.load(Ordering::SeqCst);

        // 100 rebuilds with the same `SceneScope` while leaving the
        // scope's own dirty flag clear. Pre-fix this would re-invoke
        // the factory 100 times. With the cache it stays at the
        // post-first-rebuild baseline.
        for _ in 0..100 {
            // Force descendant-dirty walks: mark the child dirty so the
            // reconciler walks through the scope, but leave the scope
            // itself clean (matching the real-world case where leaf
            // Reactive leaf elements fire while the enclosing scope's
            // subscriptions are quiet).
            if let Some(child) = element.active.first_mut() {
                Reconciler::mark_tree_dirty(child.as_element_mut());
            }
            assert!(
                !element.dirty.rebuild_needed(),
                "self-dirty flag must stay clear so the cache hits"
            );
            view.rebuild(&mut element, &mut build_ctx);
        }

        let extra_calls = calls.load(Ordering::SeqCst) - after_first_rebuild;
        assert!(
            extra_calls <= 5,
            "100 quiet-frame rebuilds should reuse the cached box; \
             factory invoked {extra_calls} extra times (cap 5)",
        );
    }

    /// Companion to the test above: explicit invalidation of the boundary
    /// description must invalidate the cache and run the factory. This guards
    /// against an over-eager cache that would discard fresh child props.
    #[test]
    fn scene_scope_reruns_factory_when_boundary_is_explicitly_invalidated() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);
        let calls = Arc::new(AtomicU32::new(0));
        let calls_for_view = calls.clone();

        let view = SceneScope::new("workspace", move || {
            calls_for_view.fetch_add(1, Ordering::SeqCst);
            Box::new(TextView::new("ok"))
        });

        let mut element = view.build(&mut build_ctx);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Self-dirty rebuild must re-invoke the factory.
        element.dirty.mark_rebuild();
        view.rebuild(&mut element, &mut build_ctx);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "self-dirty rebuild must invalidate the cache and run the factory"
        );
    }

    /// Same regression coverage as `scene_scope_skips_factory_…` but
    /// for the `SceneSwitch` constructor. Both share the
    /// `SceneScopeElement` backing type, so the cache lives on the
    /// same field — but the `View` impls are distinct and need
    /// independent test coverage.
    #[test]
    fn scene_switch_skips_factory_on_pure_descendant_dirty_walks() {
        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);
        let calls = Arc::new(AtomicU32::new(0));
        let calls_for_view = calls.clone();

        let view = SceneSwitch::new("login", move |_scene| {
            calls_for_view.fetch_add(1, Ordering::SeqCst);
            Box::new(TextView::new("ok"))
        });

        let mut element = view.build(&mut build_ctx);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Flush the initial-build dirty bit so the cache can engage.
        view.rebuild(&mut element, &mut build_ctx);
        let after_first_rebuild = calls.load(Ordering::SeqCst);

        for _ in 0..100 {
            if let Some(child) = element.active.first_mut() {
                Reconciler::mark_tree_dirty(child.as_element_mut());
            }
            view.rebuild(&mut element, &mut build_ctx);
        }

        let extra = calls.load(Ordering::SeqCst) - after_first_rebuild;
        assert!(
            extra <= 5,
            "100 quiet-frame rebuilds should reuse the cached box; \
             SceneSwitch factory invoked {extra} extra times (cap 5)",
        );
    }

    /// Audit H6 (SceneScope arm): a scope walked only because a
    /// DESCENDANT is dirty must reconcile O(path), not O(subtree). The
    /// old flow force-marked the whole active tree (`mark_tree_dirty`
    /// in `rebuild_scene`) even on the cached-view path — where the
    /// view is the very one the tree was last reconciled against — so
    /// one dirty leaf under a clean scope re-ran every sibling's
    /// factory on every write.
    #[test]
    fn clean_scene_scope_reconciles_only_the_dirty_path() {
        use crate::component::VStack;
        use crate::state::Observable;

        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = BuildContext::with_state_support(
            &env,
            harness.registry.clone(),
            harness.storage.clone(),
            harness.signal.clone(),
        );
        let runtime = test_runtime();
        let mut mount_ctx = test_mount_context(&runtime, harness.scheduler);
        let mut reconciler = Reconciler::for_test_only();

        let inner_obs: Vec<Observable<u32>> = (0..4).map(|_| Observable::new(0u32)).collect();
        let inner_counts: Vec<Arc<AtomicU32>> =
            (0..4).map(|_| Arc::new(AtomicU32::new(0))).collect();
        let scope_count = Arc::new(AtomicU32::new(0));

        let inner_for_view = inner_obs.clone();
        let counts_for_view = inner_counts.clone();
        let scope_count_for_view = scope_count.clone();
        let nested_scope = move |index: usize| {
            let count = counts_for_view[index].clone();
            let source = inner_for_view[index].clone();
            Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let value = ctx.read(&source);
                count.fetch_add(1, Ordering::SeqCst);
                TextView::new(format!("v{value}"))
            })
        };
        let view = SceneScope::new("workspace", move || {
            scope_count_for_view.fetch_add(1, Ordering::SeqCst);
            Box::new(VStack::new((
                nested_scope(0),
                nested_scope(1),
                nested_scope(2),
                nested_scope(3),
            )))
        });

        // Initial build (the build + subscription-establishment flow runs
        // factories more than once by design), then one clean frame to
        // settle. Counters are asserted as DELTAS from this warm baseline.
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
        let counts = |c: &[Arc<AtomicU32>]| {
            c.iter()
                .map(|n| n.load(Ordering::SeqCst))
                .collect::<Vec<_>>()
        };
        let baseline = counts(&inner_counts);
        let scope_baseline = scope_count.load(Ordering::SeqCst);

        // A clean frame touches nothing.
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
        assert_eq!(
            counts(&inner_counts),
            baseline,
            "clean frame must not rebuild"
        );

        // ONE inner source fires. The scope is walked (descendant dirty)
        // but its own factory's sources did not fire, so the cached view
        // is reused and the walk must dirty-skip the three clean
        // siblings: only the dirty nested scope's factory may run.
        inner_obs[2].set(7);
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
        let expected: Vec<u32> = baseline
            .iter()
            .enumerate()
            .map(|(i, n)| if i == 2 { n + 1 } else { *n })
            .collect();
        assert_eq!(
            counts(&inner_counts),
            expected,
            "one dirty leaf under a clean SceneScope must not re-run sibling factories",
        );
        assert_eq!(
            scope_count.load(Ordering::SeqCst),
            scope_baseline,
            "scope factory must not re-run when only a descendant is dirty",
        );
    }

    /// Allocation regression: 100 quiet rebuilds with the same scene
    /// id and a self-clean scope must allocate at most 5 times total
    /// across the system allocator. Live guard (audit E7): kui's
    /// lib-test binary installs the counting allocator and the delta
    /// is thread-local, so this bites on every `cargo test` run.
    #[test]
    fn scene_scope_quiet_rebuild_allocates_under_threshold() {
        use crate::alloc_counter::AllocSnapshot;

        let env = Environment::new();
        let (mut build_ctx, _registry, _storage, _tx) = test_context(&env);

        let view = SceneScope::new("workspace", || Box::new(TextView::new("ok")));
        let mut element = view.build(&mut build_ctx);

        // Flush the initial-build dirty bit. The first rebuild is the
        // factory-invoking pass; subsequent quiet rebuilds are the
        // ones the cache targets.
        view.rebuild(&mut element, &mut build_ctx);

        // Now measure 100 quiet rebuilds.
        let before = AllocSnapshot::current_thread();
        for _ in 0..100 {
            if let Some(child) = element.active.first_mut() {
                Reconciler::mark_tree_dirty(child.as_element_mut());
            }
            view.rebuild(&mut element, &mut build_ctx);
        }
        let after = AllocSnapshot::current_thread();
        let delta = after.delta_since(before);

        assert!(
            delta.allocs <= 5,
            "100 quiet SceneScope rebuilds should allocate ≤5 times; got {}",
            delta.allocs,
        );
    }
}
