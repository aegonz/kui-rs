//! Theme provider view wrapper.

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use std::sync::Arc;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::environment::{AnyThemeController, Environment, ThemeController, ThemeSignalHandle};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A view that overrides the theme for its subtree.
pub struct ThemeProvider<Content> {
    content: Content,
    controller: Arc<dyn AnyThemeController>,
}

impl<Content> ThemeProvider<Content> {
    /// Create a theme provider around content.
    pub fn new<P, T>(content: Content, controller: ThemeController<P, T>) -> Self
    where
        P: Clone + PartialEq + Send + Sync + 'static,
        T: Clone + PartialEq + Send + Sync + 'static,
    {
        Self {
            content,
            controller: controller.erased(),
        }
    }
}

impl<Content: View> View for ThemeProvider<Content> {
    type Element = ThemeProviderElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let theme_signal = ctx
            .redraw_signal()
            .map(|signal| self.controller.attach_redraw_signal(signal.clone()));

        let mut env = ctx.environment().child();
        self.controller.install(&mut env);
        let child = ctx.with_environment(&env, |ctx| self.content.build_any(ctx));

        ThemeProviderElement {
            id: ElementId::new(),
            child,
            controller: self.controller.clone(),
            theme_signal,
            env_cache: crate::environment::ScopedEnvCache::new(),
            layout_env_cache: crate::environment::ScopedEnvCache::new(),
            last_layout_revision: None,
            child_bounds: [Rect::ZERO],
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the child's outcome passes
    /// through under the themed environment; a type switch replaces the
    /// element (structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        if let Some(signal) = ctx.redraw_signal() {
            element.theme_signal = Some(self.controller.attach_redraw_signal(signal.clone()));
        }

        let mut env = ctx.environment().child();
        self.controller.install(&mut env);
        let (child_outcome, matched) = ctx.with_environment(&env, |ctx| {
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx)
        });

        let outcome = if matched {
            child_outcome
        } else {
            let new_child =
                ctx.with_environment(&env, |ctx| Reconciler::build_settled(&self.content, ctx));
            let old = std::mem::replace(&mut element.child, new_child);
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            crate::component::RebuildOutcome::StructureChanged
        };

        element.controller = self.controller.clone();
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ThemeProvider`].
pub struct ThemeProviderElement {
    id: ElementId,
    child: ElementNode,
    controller: Arc<dyn AnyThemeController>,
    /// This provider's redraw registration on `controller`, detached on drop.
    theme_signal: Option<ThemeSignalHandle>,
    /// Identity-stable child-env cache for the render walk (audit
    /// C-022). Keyed on the controller's live `revision()`, so theme
    /// switches invalidate without a rebuild.
    env_cache: crate::environment::ScopedEnvCache,
    /// Identity-stable child-env cache for the LAYOUT walk (audit
    /// C-023). Separate instance — see
    /// [`crate::component::layout::StylingScopeElement`]'s field docs.
    layout_env_cache: crate::environment::ScopedEnvCache,
    /// Controller `revision()` observed by the previous layout pass.
    /// When it moved (a theme switch — with or without a rebuild), the
    /// child subtree is layout-invalidated first (audit H7: the owner
    /// cache keys on id + constraints only).
    last_layout_revision: Option<u64>,
    child_bounds: [Rect; 1],
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl ThemeProviderElement {
    fn build_child_environment(&self, parent: &Environment) -> Environment {
        let mut env = parent.child();
        self.controller.install(&mut env);
        env
    }

    fn child_environment(&self, parent: &Environment) -> Environment {
        self.env_cache
            .get_or_build(parent, self.controller.revision(), |parent| {
                self.build_child_environment(parent)
            })
    }

    fn layout_child_environment(&self, parent: &Environment, revision: u64) -> Environment {
        self.layout_env_cache
            .get_or_build(parent, revision, |parent| {
                self.build_child_environment(parent)
            })
    }
}

impl Element for ThemeProviderElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Thread the themed environment through the layout walk (audit
        // C-023): subtrees built during layout (scroll-realized cells) must
        // resolve the scoped theme, not the root env. Cached per the C-022
        // identity discipline; a revision move layout-invalidates the
        // subtree per the H7 contract — see `StylingScopeElement::layout`.
        let revision = self.controller.revision();
        let env = self.layout_child_environment(ctx.environment(), revision);
        if self
            .last_layout_revision
            .is_some_and(|previous| previous != revision)
        {
            ctx.invalidate_layout_subtree(self.child.as_element());
        }
        self.last_layout_revision = Some(revision);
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

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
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

impl Lifecycle for ThemeProviderElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ThemeProviderElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventOutcome;
    use crate::environment::{SystemColorScheme, ThemeMode, ThemeSelection};

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct TestTheme(&'static str);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Palette {
        Parent,
        Child,
    }

    fn controller(palette: Palette) -> ThemeController<Palette, TestTheme> {
        ThemeController::new(
            ThemeSelection::new(ThemeMode::Dark, palette),
            SystemColorScheme::Dark,
            |selection, _| match selection.palette {
                Palette::Parent => TestTheme("parent"),
                Palette::Child => TestTheme("child"),
            },
        )
    }

    struct ProbeView;

    struct ProbeElement {
        theme_name: Option<&'static str>,
        id: ElementId,
    }

    impl View for ProbeView {
        type Element = ProbeElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            ProbeElement {
                theme_name: ctx.theme::<TestTheme>().map(|theme| theme.0),
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            let next = ctx.theme::<TestTheme>().map(|theme| theme.0);
            let changed = element.theme_name != next;
            element.theme_name = next;
            changed
        }
    }

    impl Element for ProbeElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }
    impl EventHandler for ProbeElement {
        fn on_event(
            &mut self,
            _event: &InputEvent,
            _ctx: &EventContext,
            _bounds: Rect,
        ) -> EventOutcome {
            EventOutcome::ignored()
        }
    }

    #[test]
    fn theme_provider_overrides_parent_environment_for_child() {
        let mut env = Environment::new();
        controller(Palette::Parent).install(&mut env);
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let provider = ThemeProvider::new(ProbeView, controller(Palette::Child));

        let element = provider.build(&mut ctx);

        let probe = element
            .child
            .as_any()
            .downcast_ref::<ProbeElement>()
            .expect("theme provider should build probe child");
        assert_eq!(probe.theme_name, Some("child"));
        assert_eq!(
            env.app_theme::<TestTheme>().map(|theme| theme.0),
            Some("parent")
        );
    }

    /// V0 grew the controller's signal list by one entry per build and per
    /// rebuild. A provider now keeps one entry per window, and dropping it
    /// detaches that entry.
    #[test]
    fn rebuilding_a_provider_keeps_one_theme_signal_per_window() {
        let controller = controller(Palette::Child);
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut ctx = h.build_context(&env);
        let view = ThemeProvider::new(ProbeView, controller.clone());
        let mut element = view.build(&mut ctx);
        for _ in 0..100 {
            let _ = view.rebuild(&mut element, &mut ctx);
        }
        assert_eq!(controller.redraw_signal_count(), 1);
        drop(element);
        assert_eq!(controller.redraw_signal_count(), 0);
    }
}
