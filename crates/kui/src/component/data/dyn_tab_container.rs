//! Dynamic tab container for heterogeneous tab content.
//!
//! Unlike [`TabContainer<T>`](super::TabContainer) which requires all tabs to be
//! the same type, `DynTabContainer` accepts `Vec<Box<dyn AnyView>>` allowing
//! different view types per tab.
//!
//! # Example
//!
//! ```ignore
//! DynTabContainer::new(selected_tab, vec![
//!     Box::new(DashboardView::new()),
//!     Box::new(ChartView::new()),
//!     Box::new(SettingsView::new()),
//! ])
//! ```

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A tab container that accepts heterogeneous view types.
///
/// Only the selected tab is built and mounted. When switching tabs,
/// the old tab is properly unmounted before the new tab is mounted.
pub struct DynTabContainer {
    /// Currently selected tab index.
    selected: usize,
    /// Tab views (different types allowed).
    tabs: Vec<Box<dyn AnyView>>,
}

impl DynTabContainer {
    /// Create a new dynamic tab container.
    ///
    /// # Arguments
    ///
    /// * `selected` - Index of the initially selected tab (clamped to valid range)
    /// * `tabs` - Vector of tab views (can be different types)
    pub fn new(selected: usize, tabs: Vec<Box<dyn AnyView>>) -> Self {
        let selected = if tabs.is_empty() {
            0
        } else {
            selected.min(tabs.len() - 1)
        };
        Self { selected, tabs }
    }

    /// Get the currently selected tab index.
    #[inline]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Get the number of tabs.
    #[inline]
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }
}

impl View for DynTabContainer {
    type Element = DynTabContainerElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let content = if !self.tabs.is_empty() && self.selected < self.tabs.len() {
            vec![self.tabs[self.selected].build_any(ctx)]
        } else {
            vec![]
        };

        DynTabContainerElement {
            id: ElementId::new(),
            selected: self.selected,
            tab_count: self.tabs.len(),
            content,
            bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): a tab switch swaps the
    /// subtree (structural); the active tab's outcome passes through
    /// otherwise.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;

        element.tab_count = self.tabs.len();

        let outcome = if self.selected != element.selected {
            // Tab changed - unmount old, build new
            for child in element.content.drain(..) {
                element.retained.retain_or_unmount(
                    child,
                    element.bounds,
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
            }

            element.content = if !self.tabs.is_empty() && self.selected < self.tabs.len() {
                vec![Reconciler::build_settled(
                    self.tabs[self.selected].as_ref(),
                    ctx,
                )]
            } else {
                vec![]
            };

            element.selected = self.selected;
            RebuildOutcome::StructureChanged
        } else {
            // Same tab - reconcile content
            if !self.tabs.is_empty() && self.selected < self.tabs.len() {
                if element.content.is_empty() {
                    // No content yet, build it
                    element.content = vec![Reconciler::build_settled(
                        self.tabs[self.selected].as_ref(),
                        ctx,
                    )];
                    RebuildOutcome::StructureChanged
                } else {
                    let (child_outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
                        self.tabs[self.selected].as_ref(),
                        element.content[0].as_mut(),
                        ctx,
                    );
                    if type_matched {
                        child_outcome
                    } else {
                        // Type mismatch - unmount old, build new
                        let old = std::mem::replace(
                            &mut element.content[0],
                            Reconciler::build_settled(self.tabs[self.selected].as_ref(), ctx),
                        );
                        element.retained.retain_or_unmount(
                            old,
                            element.bounds,
                            ctx.transaction(),
                            &ctx.lifecycle_context(),
                        );
                        RebuildOutcome::StructureChanged
                    }
                }
            } else {
                // No tabs or invalid selection - clear content
                let had_content = !element.content.is_empty();
                for child in element.content.drain(..) {
                    element.retained.retain_or_unmount(
                        child,
                        element.bounds,
                        ctx.transaction(),
                        &ctx.lifecycle_context(),
                    );
                }
                if had_content {
                    RebuildOutcome::StructureChanged
                } else {
                    RebuildOutcome::NoChange
                }
            }
        };

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`DynTabContainer`].
pub struct DynTabContainerElement {
    /// Stable element id.
    id: ElementId,
    /// Currently selected tab index.
    selected: usize,
    /// Total number of tabs.
    tab_count: usize,
    /// Content of the selected tab (lazily built).
    /// Stored as Vec to enable slice-based children() API.
    content: Vec<ElementNode>,
    /// Cached bounds.
    bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags.
    dirty: DirtyFlags,
}

impl DynTabContainerElement {
    /// Get the currently selected tab index.
    #[inline]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Get the total number of tabs.
    #[inline]
    pub fn tab_count(&self) -> usize {
        self.tab_count
    }

    /// Check if there is content (a tab is selected and built).
    #[inline]
    pub fn has_content(&self) -> bool {
        !self.content.is_empty()
    }
}

impl Element for DynTabContainerElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: lay out the selected tab (the owner caches it) and
        // adopt its size. The tab fills this transparent container, so its
        // LOCAL bounds sit at origin with the measured size.
        if let Some(content) = self.content.first_mut() {
            let size = ctx.layout_child(content, constraints, true);
            self.bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
            constraints.constrain(size)
        } else {
            constraints.constrain(Size::ZERO)
        }
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        if let Some(content) = self.content.first() {
            // Child renders at local origin - no transform needed (already at 0,0)
            content.render(ctx, size);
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
        &self.content
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.content
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        if self.content.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&self.bounds)
        }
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

impl Lifecycle for DynTabContainerElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for DynTabContainerElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Some(content) = self.content.first_mut() {
            // Pass ABSOLUTE bounds to child (child fills entire container)
            content.on_event(event, ctx, bounds)
        } else {
            EventOutcome::ignored()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::{Empty, RectView};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::lifecycle::MountContext;
    use crate::reconciler::Reconciler;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Create a test mount context.
    fn test_mount_context() -> MountContext {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let h = crate::test_redraw::test_redraw_harness();
        MountContext::new(runtime.handle().clone(), h.scheduler)
    }

    // Tracked view for lifecycle testing
    struct TrackedView {
        id: String,
        mount_count: Arc<AtomicU32>,
        unmount_count: Arc<AtomicU32>,
    }

    impl Clone for TrackedView {
        fn clone(&self) -> Self {
            Self {
                id: self.id.clone(),
                mount_count: self.mount_count.clone(),
                unmount_count: self.unmount_count.clone(),
            }
        }
    }

    struct TrackedElement {
        mount_count: Arc<AtomicU32>,
        unmount_count: Arc<AtomicU32>,
    }

    impl View for TrackedView {
        type Element = TrackedElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackedElement {
                mount_count: self.mount_count.clone(),
                unmount_count: self.unmount_count.clone(),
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
            ElementId::default()
        }
    }
    impl Lifecycle for TrackedElement {
        fn on_mount(&mut self, _ctx: &mut MountContext) {
            self.mount_count.fetch_add(1, Ordering::SeqCst);
        }

        fn on_unmount(&mut self, _ctx: &LifecycleContext) {
            self.unmount_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn test_dyn_tab_container_build_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let container = DynTabContainer::new(0, vec![]);
        let element = container.build(&mut ctx);

        assert_eq!(element.selected(), 0);
        assert_eq!(element.tab_count(), 0);
        assert!(!element.has_content());
    }

    #[test]
    fn test_dyn_tab_container_build_with_tabs() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs: Vec<Box<dyn AnyView>> =
            vec![Box::new(Empty), Box::new(RectView::new()), Box::new(Empty)];
        let container = DynTabContainer::new(1, tabs);
        let element = container.build(&mut ctx);

        assert_eq!(element.selected(), 1);
        assert_eq!(element.tab_count(), 3);
        assert!(element.has_content());
    }

    #[test]
    fn test_dyn_tab_container_clamp_selected() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs: Vec<Box<dyn AnyView>> = vec![Box::new(Empty), Box::new(Empty)];
        let container = DynTabContainer::new(5, tabs);
        let element = container.build(&mut ctx);

        // Should clamp to last valid index
        assert_eq!(element.selected(), 1);
    }

    #[test]
    fn test_dyn_tab_container_lazy_mounting() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let mount_counts: Vec<_> = (0..3).map(|_| Arc::new(AtomicU32::new(0))).collect();
        let unmount_counts: Vec<_> = (0..3).map(|_| Arc::new(AtomicU32::new(0))).collect();

        let tabs: Vec<Box<dyn AnyView>> = (0..3)
            .map(|i| {
                Box::new(TrackedView {
                    id: format!("tab_{}", i),
                    mount_count: mount_counts[i].clone(),
                    unmount_count: unmount_counts[i].clone(),
                }) as Box<dyn AnyView>
            })
            .collect();

        // Build with tab 0 selected
        let container = DynTabContainer::new(0, tabs);
        let mut element = container.build(&mut ctx);

        // Mount using Reconciler
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Only tab 0 should be mounted
        assert_eq!(mount_counts[0].load(Ordering::SeqCst), 1);
        assert_eq!(mount_counts[1].load(Ordering::SeqCst), 0);
        assert_eq!(mount_counts[2].load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_dyn_tab_container_switch_lifecycle() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let tab0_mount = Arc::new(AtomicU32::new(0));
        let tab0_unmount = Arc::new(AtomicU32::new(0));
        let tab1_mount = Arc::new(AtomicU32::new(0));
        let tab1_unmount = Arc::new(AtomicU32::new(0));

        let make_tabs = || -> Vec<Box<dyn AnyView>> {
            vec![
                Box::new(TrackedView {
                    id: "tab_0".to_string(),
                    mount_count: tab0_mount.clone(),
                    unmount_count: tab0_unmount.clone(),
                }),
                Box::new(TrackedView {
                    id: "tab_1".to_string(),
                    mount_count: tab1_mount.clone(),
                    unmount_count: tab1_unmount.clone(),
                }),
            ]
        };

        // Build with tab 0 selected
        let container0 = DynTabContainer::new(0, make_tabs());
        let mut element = container0.build(&mut ctx);
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        assert_eq!(tab0_mount.load(Ordering::SeqCst), 1);
        assert_eq!(tab0_unmount.load(Ordering::SeqCst), 0);

        // Switch to tab 1
        let container1 = DynTabContainer::new(1, make_tabs());
        container1.rebuild(&mut element, &mut ctx);
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Tab 0 should be unmounted, tab 1 should be mounted
        assert_eq!(tab0_unmount.load(Ordering::SeqCst), 1);
        assert_eq!(tab1_mount.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_dyn_tab_container_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let tabs: Vec<Box<dyn AnyView>> = vec![Box::new(RectView::new().size(100.0, 50.0))];
        let container = DynTabContainer::new(0, tabs);
        let mut element = container.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 50.0);
    }

    #[test]
    fn test_dyn_tab_container_layout_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let container = DynTabContainer::new(0, vec![]);
        let mut element = container.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size, Size::ZERO);
    }

    #[test]
    fn test_dyn_tab_container_children_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs: Vec<Box<dyn AnyView>> = vec![Box::new(Empty), Box::new(Empty), Box::new(Empty)];
        let container = DynTabContainer::new(1, tabs);
        let element = container.build(&mut ctx);

        // children() should expose the built content
        assert_eq!(Element::children(&element).len(), 1);
    }

    #[test]
    fn test_dyn_tab_container_children_empty_when_no_tabs() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let container = DynTabContainer::new(0, vec![]);
        let element = container.build(&mut ctx);

        assert_eq!(Element::children(&element).len(), 0);
    }

    #[test]
    fn test_dyn_tab_container_heterogeneous_types() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // Mix of different view types
        let tabs: Vec<Box<dyn AnyView>> = vec![
            Box::new(Empty),
            Box::new(RectView::new().size(50.0, 50.0)),
            Box::new(RectView::new().fill(crate::style::Color::RED)),
        ];

        let container = DynTabContainer::new(0, tabs);
        let element = container.build(&mut ctx);

        assert_eq!(element.tab_count(), 3);
        assert!(element.has_content());
    }
}
