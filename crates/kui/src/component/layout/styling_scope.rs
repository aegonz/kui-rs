//! Generic environment-injecting wrapper used by the styling modifiers.
//!
//! [`StylingScope`] inserts a single typed value into a child environment and
//! reconciles its content under that scope. It is the building block behind
//! `.foreground_color`, `.tint`, `.line_limit`, `.truncation_mode`,
//! `.minimum_scale_factor`, and the per-atom font modifiers
//! (`.font_family`, `.font_size`, `.font_weight`, `.italic`).
//!
//! See [`crate::environment::styling`](crate::environment) for the value
//! types and precedence rules.

use std::sync::Arc;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A view that inserts a typed value into a child environment.
///
/// `V` must be `Send + Sync + Clone + PartialEq + 'static`. The value is
/// inserted into a fresh child environment that inherits from the
/// parent — adjacent siblings of the wrapper see the parent environment
/// unchanged.
#[derive(Debug, Clone)]
pub struct StylingScope<Content, V> {
    content: Content,
    value: V,
}

impl<Content: View, V> StylingScope<Content, V>
where
    V: Send + Sync + Clone + PartialEq + 'static,
{
    /// Wrap `content` with a child environment that contains `value`.
    #[inline]
    pub const fn new(content: Content, value: V) -> Self {
        Self { content, value }
    }
}

impl<Content: View, V> View for StylingScope<Content, V>
where
    V: Send + Sync + Clone + PartialEq + 'static,
{
    type Element = StylingScopeElement<V>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let mut env = ctx.environment().child();
        env.insert(self.value.clone());
        let child = ctx.with_environment(&env, |ctx| self.content.build_any(ctx));

        StylingScopeElement {
            id: ElementId::new(),
            child,
            value: self.value.clone(),
            env_cache: crate::environment::ScopedEnvCache::new(),
            layout_env_cache: crate::environment::ScopedEnvCache::new(),
            value_generation: 0,
            last_layout_generation: None,
            child_bounds: [Rect::ZERO],
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through (type switch
    /// replaces the element — structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let value_changed = element.value != self.value;
        if value_changed {
            element.value = self.value.clone();
            element.value_generation = element.value_generation.wrapping_add(1);
        }

        let mut env = ctx.environment().child();
        env.insert(element.value.clone());
        let (child_outcome, matched) = ctx.with_environment(&env, |ctx| {
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx)
        });
        let child_outcome = if matched {
            child_outcome
        } else {
            let new_child = ctx.with_environment(&env, |ctx| self.content.build_any(ctx));
            let old = std::mem::replace(&mut element.child, new_child);
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };

        let own = if value_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }
}

/// Element backing [`StylingScope`].
pub struct StylingScopeElement<V>
where
    V: Send + Sync + Clone + PartialEq + 'static,
{
    id: ElementId,
    child: ElementNode,
    value: V,
    /// Identity-stable child-env cache for the render walk (audit C-022).
    env_cache: crate::environment::ScopedEnvCache,
    /// Identity-stable child-env cache for the LAYOUT walk (audit
    /// C-023). A separate instance from `env_cache`: the layout walk
    /// can see a different parent environment than the render walk
    /// (e.g. under a `ContainerQuery`, which scopes layout only), and
    /// sharing one single-slot cache would let the two walks evict
    /// each other every frame — re-minting env identities and
    /// regressing C-022.
    layout_env_cache: crate::environment::ScopedEnvCache,
    /// Bumped when `value` changes so the caches invalidate.
    value_generation: u64,
    /// `value_generation` observed by the previous layout pass. When it
    /// moved, the child subtree is layout-invalidated first (audit H7:
    /// the owner cache keys on id + constraints only, so descendants
    /// behind a constraints firewall would otherwise serve results
    /// computed under the old scoped value).
    last_layout_generation: Option<u64>,
    child_bounds: [Rect; 1],
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl<V> StylingScopeElement<V>
where
    V: Send + Sync + Clone + PartialEq + 'static,
{
    fn build_child_environment(&self, parent: &Environment) -> Environment {
        let mut env = parent.child();
        env.insert(self.value.clone());
        env
    }

    fn child_environment(&self, parent: &Environment) -> Environment {
        self.env_cache
            .get_or_build(parent, self.value_generation, |parent| {
                self.build_child_environment(parent)
            })
    }

    fn layout_child_environment(&self, parent: &Environment) -> Environment {
        self.layout_env_cache
            .get_or_build(parent, self.value_generation, |parent| {
                self.build_child_environment(parent)
            })
    }

    /// Borrow the env value this scope injects. Useful for tests.
    #[inline]
    pub const fn value(&self) -> &V {
        &self.value
    }
}

impl<V> Element for StylingScopeElement<V>
where
    V: Send + Sync + Clone + PartialEq + 'static,
{
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Thread the scoped environment through the layout walk (audit
        // C-023): subtrees BUILT during layout (scroll-realized rows/cells,
        // GeometryReader children) and layout-time env readers must see the
        // same scoped values that build/rebuild/render see. The env comes
        // from a layout-walk `ScopedEnvCache`, so quiet passes reuse the
        // same Arc identities and stay fingerprint-stable (audit C-022).
        let env = self.layout_child_environment(ctx.environment());
        // Audit H7: the owner's layout cache cannot see the environment, so
        // a CHANGED injected value must layout-invalidate the subtree first.
        if self
            .last_layout_generation
            .is_some_and(|generation| generation != self.value_generation)
        {
            ctx.invalidate_layout_subtree(self.child.as_element());
        }
        self.last_layout_generation = Some(self.value_generation);
        let child_size = ctx.layout_child_in_env(&mut self.child, constraints, true, &env);
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        child_size
    }

    fn observes_descendant_layout(&self) -> bool {
        true
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let env = self.child_environment(ctx.environment());
        ctx.with_environment(env, |ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render_culled(ctx, size);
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

impl<V> Lifecycle for StylingScopeElement<V>
where
    V: Send + Sync + Clone + PartialEq + 'static,
{
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl<V> EventHandler for StylingScopeElement<V>
where
    V: Send + Sync + Clone + PartialEq + 'static,
{
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

/// View that inserts every set atom of an [`EnvFont`](crate::environment::EnvFont)
/// into the child environment so `.font(...)` composes from sparse partial
/// specs without unsetting unrelated atoms.
#[derive(Debug, Clone)]
pub struct FontScope<Content> {
    content: Content,
    spec: crate::environment::EnvFont,
}

impl<Content: View> FontScope<Content> {
    /// Wrap `content` with the given (possibly sparse) font spec.
    #[inline]
    pub const fn new(content: Content, spec: crate::environment::EnvFont) -> Self {
        Self { content, spec }
    }
}

fn install_font_atoms(env: &mut Environment, spec: &crate::environment::EnvFont) {
    if let Some(family) = &spec.family {
        env.insert(crate::environment::EnvFontFamily(family.clone()));
    }
    if let Some(size) = spec.size {
        env.insert(crate::environment::EnvFontSize(size));
    }
    if let Some(weight) = spec.weight {
        env.insert(crate::environment::EnvFontWeight(weight));
    }
    if let Some(italic) = spec.italic {
        env.insert(crate::environment::EnvFontItalic(italic));
    }
}

impl<Content: View> View for FontScope<Content> {
    type Element = FontScopeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let mut env = ctx.environment().child();
        install_font_atoms(&mut env, &self.spec);
        let child = ctx.with_environment(&env, |ctx| self.content.build_any(ctx));

        FontScopeElement {
            id: ElementId::new(),
            child,
            spec: Arc::new(self.spec.clone()),
            env_cache: crate::environment::ScopedEnvCache::new(),
            layout_env_cache: crate::environment::ScopedEnvCache::new(),
            spec_generation: 0,
            last_layout_generation: None,
            child_bounds: [Rect::ZERO],
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through (type switch
    /// replaces the element — structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let spec_changed = *element.spec != self.spec;
        if spec_changed {
            element.spec = Arc::new(self.spec.clone());
            element.spec_generation = element.spec_generation.wrapping_add(1);
        }

        let mut env = ctx.environment().child();
        install_font_atoms(&mut env, &element.spec);
        let (child_outcome, matched) = ctx.with_environment(&env, |ctx| {
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx)
        });
        let child_outcome = if matched {
            child_outcome
        } else {
            let new_child = ctx.with_environment(&env, |ctx| self.content.build_any(ctx));
            let old = std::mem::replace(&mut element.child, new_child);
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };

        let own = if spec_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }
}

/// Element backing [`FontScope`].
pub struct FontScopeElement {
    id: ElementId,
    child: ElementNode,
    spec: Arc<crate::environment::EnvFont>,
    /// Identity-stable child-env cache for the render walk (audit C-022).
    env_cache: crate::environment::ScopedEnvCache,
    /// Identity-stable child-env cache for the LAYOUT walk (audit C-023).
    /// Separate instance — see [`StylingScopeElement::layout_env_cache`].
    layout_env_cache: crate::environment::ScopedEnvCache,
    /// Bumped when `spec` changes so the caches invalidate.
    spec_generation: u64,
    /// `spec_generation` observed by the previous layout pass (audit H7,
    /// see [`StylingScopeElement::last_layout_generation`]).
    last_layout_generation: Option<u64>,
    child_bounds: [Rect; 1],
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl FontScopeElement {
    fn build_child_environment(&self, parent: &Environment) -> Environment {
        let mut env = parent.child();
        install_font_atoms(&mut env, &self.spec);
        env
    }

    fn child_environment(&self, parent: &Environment) -> Environment {
        self.env_cache
            .get_or_build(parent, self.spec_generation, |parent| {
                self.build_child_environment(parent)
            })
    }

    fn layout_child_environment(&self, parent: &Environment) -> Environment {
        self.layout_env_cache
            .get_or_build(parent, self.spec_generation, |parent| {
                self.build_child_environment(parent)
            })
    }

    /// Borrow the partial font spec this scope injects. Useful for tests.
    #[inline]
    pub fn spec(&self) -> &crate::environment::EnvFont {
        &self.spec
    }
}

impl Element for FontScopeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Thread the font-atom scope through the layout walk — see
        // `StylingScopeElement::layout` (audits C-023 / C-022 / H7).
        let env = self.layout_child_environment(ctx.environment());
        if self
            .last_layout_generation
            .is_some_and(|generation| generation != self.spec_generation)
        {
            ctx.invalidate_layout_subtree(self.child.as_element());
        }
        self.last_layout_generation = Some(self.spec_generation);
        let child_size = ctx.layout_child_in_env(&mut self.child, constraints, true, &env);
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        child_size
    }

    fn observes_descendant_layout(&self) -> bool {
        true
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let env = self.child_environment(ctx.environment());
        ctx.with_environment(env, |ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render_culled(ctx, size);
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

impl Lifecycle for FontScopeElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for FontScopeElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::{EnvFont, EnvFontFamily, EnvFontSize, EnvFontWeight, ForegroundColor};
    use crate::style::{Color, FontWeight};

    #[test]
    fn styling_scope_inserts_value_into_child_env() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let scope = StylingScope::new(Empty, ForegroundColor(Color::RED));
        let element = scope.build(&mut ctx);
        assert_eq!(element.value().0, Color::RED);
    }

    #[test]
    fn styling_scope_rebuild_detects_value_change() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let first = StylingScope::new(Empty, ForegroundColor(Color::RED));
        let mut element = first.build(&mut ctx);

        let second = StylingScope::new(Empty, ForegroundColor(Color::BLUE));
        let changed = second.rebuild(&mut element, &mut ctx);
        assert!(changed);
        assert_eq!(element.value().0, Color::BLUE);
    }

    /// Audit C-022 pin: a scope's child environment must be
    /// identity-stable across render walks. `child_environment` runs on
    /// EVERY produced frame's paint walk; minting fresh Arcs each call
    /// changes `content_fingerprint()` for the whole subtree, so every
    /// fingerprint-keyed cache below any styling scope (e.g. Button's
    /// content-env cache) misses every frame — SwiftUI's environment
    /// over-invalidation mistake, imported.
    #[test]
    fn child_environment_is_fingerprint_stable_across_render_walks() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = StylingScope::new(Empty, ForegroundColor(Color::RED)).build(&mut ctx);

        let parent = Environment::new();
        let first = element.child_environment(&parent).content_fingerprint();
        let second = element.child_environment(&parent).content_fingerprint();
        assert_eq!(
            first, second,
            "repeated child_environment calls against the same parent must \
             produce fingerprint-identical environments (audit C-022)"
        );
    }

    /// Audit C-022: a rebuild that CHANGES the injected value must mint a
    /// new environment identity (downstream caches must invalidate).
    #[test]
    fn child_environment_identity_changes_when_value_changes() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = StylingScope::new(Empty, ForegroundColor(Color::RED)).build(&mut ctx);

        let parent = Environment::new();
        let before = element.child_environment(&parent).content_fingerprint();

        let _ =
            StylingScope::new(Empty, ForegroundColor(Color::BLUE)).rebuild(&mut element, &mut ctx);
        let after = element.child_environment(&parent).content_fingerprint();
        assert_ne!(
            before, after,
            "a value change must produce a new environment identity so \
             fingerprint-keyed caches below the scope invalidate"
        );
    }

    #[test]
    fn styling_scope_rebuild_skips_when_value_unchanged_and_child_stable() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = StylingScope::new(Empty, ForegroundColor(Color::RED));
        let mut element = view.build(&mut ctx);

        let changed = view.rebuild(&mut element, &mut ctx);
        assert!(!changed);
    }

    #[test]
    fn font_scope_installs_only_present_atoms() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = FontScope::new(Empty, EnvFont::size_only(20.0));
        let element = view.build(&mut ctx);
        assert_eq!(element.spec().size, Some(20.0));
        assert!(element.spec().family.is_none());
    }

    #[test]
    fn font_scope_full_spec_installs_all_atoms_into_env() {
        let env = Environment::new();
        let mut probe_env = env.clone();
        let spec = EnvFont::new("Inter", 18.0, FontWeight::SemiBold, true);
        install_font_atoms(&mut probe_env, &spec);
        assert_eq!(
            probe_env.get::<EnvFontFamily>().map(|f| f.0.clone()),
            Some("Inter".into())
        );
        assert_eq!(probe_env.get::<EnvFontSize>().map(|s| s.0), Some(18.0));
        assert_eq!(
            probe_env.get::<EnvFontWeight>().map(|w| w.0),
            Some(FontWeight::SemiBold)
        );
    }

    #[test]
    fn font_scope_sparse_spec_leaves_other_atoms_untouched() {
        let mut env = Environment::new();
        env.insert(EnvFontWeight(FontWeight::Bold));

        let mut child = env.child();
        install_font_atoms(&mut child, &EnvFont::size_only(24.0));

        assert_eq!(child.get::<EnvFontSize>().map(|s| s.0), Some(24.0));
        assert_eq!(
            child.get::<EnvFontWeight>().map(|w| w.0),
            Some(FontWeight::Bold)
        );
    }

    #[test]
    fn foreground_color_modifier_threads_into_text_child() {
        use crate::component::VisualModifiers;
        use crate::component::primitives::{TextElement, TextView};

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = TextView::new("hello").foreground_color(Color::RED);
        let element = view.build(&mut ctx);

        let child = element.children()[0]
            .as_any()
            .downcast_ref::<TextElement>()
            .expect("foreground_color wraps a TextView");
        assert_eq!(child.style().color, Color::RED);
    }

    #[test]
    fn font_size_modifier_threads_via_stack() {
        use crate::component::VisualModifiers;
        use crate::component::layout::VStack;
        use crate::component::primitives::{TextElement, TextView};

        // VStack has no inherent `font_size` method, so the call resolves to
        // ViewExt::font_size and creates a FontScope wrapper that cascades
        // through to the descendant TextView.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = VStack::new((TextView::new("hello"),)).font_size(22.0);
        let element = view.build(&mut ctx);

        let stack = element.children()[0].as_any();
        let stack_el = stack
            .downcast_ref::<crate::component::layout::VStackElement>()
            .expect("FontScope wraps the VStack");
        let text = stack_el.children()[0]
            .as_any()
            .downcast_ref::<TextElement>()
            .expect("VStack contains the TextView");
        assert_eq!(text.style().font_size, 22.0);
    }

    /// `(scoped color, env fingerprint)` pairs recorded per layout pass.
    type LayoutEnvLog = Arc<std::sync::Mutex<Vec<(Option<Color>, u64)>>>;

    /// Probe element recording the (value, fingerprint) pair its layout
    /// pass observes on the environment — pins the audit C-023 layout
    /// threading and the C-022 identity discipline in one fixture.
    #[derive(Clone)]
    struct LayoutEnvProbe {
        seen: LayoutEnvLog,
    }

    struct LayoutEnvProbeElement {
        seen: LayoutEnvLog,
        id: ElementId,
    }

    impl View for LayoutEnvProbe {
        type Element = LayoutEnvProbeElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            LayoutEnvProbeElement {
                seen: Arc::clone(&self.seen),
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for LayoutEnvProbeElement {
        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
            self.seen.lock().expect("probe mutex poisoned").push((
                ctx.environment().get::<ForegroundColor>().map(|c| c.0),
                ctx.environment().content_fingerprint(),
            ));
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    /// Audit C-023: the scope's environment must be live during LAYOUT —
    /// subtrees built on the layout path (scroll-realized rows/cells,
    /// GeometryReader children) and layout-time env readers resolve
    /// against `LayoutCtx::environment`, not the build snapshot. Audit
    /// C-022 guard: threading it must not mint a fresh env identity per
    /// pass, or every fingerprint-keyed cache below the scope would miss
    /// every frame — the fingerprint must be stable across quiet passes.
    #[test]
    fn layout_runs_under_scoped_env_with_stable_identity() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let view = StylingScope::new(
            LayoutEnvProbe {
                seen: Arc::clone(&seen),
            },
            ForegroundColor(Color::RED),
        );
        let mut element = view.build(&mut ctx);

        let transaction = crate::animation::Transaction::default();
        for _ in 0..2 {
            let mut owner = crate::layout::LayoutOwner::new();
            let mut layout_ctx =
                crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
            Element::layout(
                &mut element,
                BoxConstraints::tight(Size::new(10.0, 10.0)),
                &mut layout_ctx,
            );
        }

        let recorded = seen.lock().expect("probe mutex poisoned").clone();
        assert_eq!(recorded.len(), 2, "probe must lay out once per pass");
        assert_eq!(
            recorded[0].0,
            Some(Color::RED),
            "layout must observe the scoped value (audit C-023)"
        );
        assert_eq!(
            recorded[1].0,
            Some(Color::RED),
            "layout must observe the scoped value on every pass (audit C-023)"
        );
        assert_eq!(
            recorded[0].1, recorded[1].1,
            "the layout-scoped environment must be fingerprint-stable across \
             quiet passes (audit C-022)"
        );
    }

    #[test]
    fn nested_modifier_inner_wins() {
        use crate::component::VisualModifiers;
        use crate::component::primitives::{TextElement, TextView};

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = TextView::new("hello")
            .foreground_color(Color::BLUE) // inner
            .foreground_color(Color::RED); // outer
        let element = view.build(&mut ctx);

        // The outermost modifier is the StylingScope<RED>, then inside is
        // StylingScope<BLUE>, then the TextView. The TextView reads its env
        // by walking outward, so the closest one (BLUE) wins.
        let inner_scope = element.children()[0].as_any();
        let inner = inner_scope
            .downcast_ref::<StylingScopeElement<ForegroundColor>>()
            .expect("inner scope");
        let text = inner.children()[0]
            .as_any()
            .downcast_ref::<TextElement>()
            .expect("text leaf");
        assert_eq!(text.style().color, Color::BLUE);
    }
}
