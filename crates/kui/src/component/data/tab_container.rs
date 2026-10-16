//! Tab container with lazy mounting.
//!
//! The tab container only builds and mounts the currently selected tab,
//! properly unmounting tabs when switching. This provides efficient memory
//! usage and clean lifecycle management.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::data::TabContainer;
//!
//! TabContainer::new(
//!     selected_tab,
//!     vec![
//!         ("Overview", OverviewView::new()),
//!         ("Details", DetailsView::new()),
//!         ("Settings", SettingsView::new()),
//!     ],
//! )
//! ```

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A container that shows one of multiple tabs at a time.
///
/// Only the selected tab is built and mounted. When switching tabs,
/// the old tab is properly unmounted before the new tab is mounted.
#[derive(Clone)]
pub struct TabContainer<T> {
    /// Currently selected tab index.
    selected: usize,
    /// Tab views (label is stored separately from view).
    tabs: Vec<T>,
}

impl<T: View + Clone> TabContainer<T> {
    /// Create a new tab container with the given tabs.
    ///
    /// # Arguments
    ///
    /// * `selected` - Index of the initially selected tab (clamped to valid range)
    /// * `tabs` - Vector of tab views
    #[inline]
    pub fn new(selected: usize, tabs: Vec<T>) -> Self {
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

impl<T: View + Clone> View for TabContainer<T> {
    type Element = TabContainerElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let content = if !self.tabs.is_empty() && self.selected < self.tabs.len() {
            vec![self.tabs[self.selected].build_any(ctx)]
        } else {
            vec![]
        };

        TabContainerElement {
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
                vec![Reconciler::build_settled(&self.tabs[self.selected], ctx)]
            } else {
                vec![]
            };

            element.selected = self.selected;
            RebuildOutcome::StructureChanged
        } else {
            // Same tab - use reconcile_any to properly clear child dirty flags
            if !self.tabs.is_empty() && self.selected < self.tabs.len() {
                if element.content.is_empty() {
                    // No content yet, build it
                    element.content =
                        vec![Reconciler::build_settled(&self.tabs[self.selected], ctx)];
                    RebuildOutcome::StructureChanged
                } else {
                    let (child_outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
                        &self.tabs[self.selected],
                        element.content[0].as_mut(),
                        ctx,
                    );
                    if type_matched {
                        child_outcome
                    } else {
                        // Type mismatch - unmount old, build new
                        let old = std::mem::replace(
                            &mut element.content[0],
                            Reconciler::build_settled(&self.tabs[self.selected], ctx),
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
                // Removing content is a topology change.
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

/// Element backing for [`TabContainer`].
pub struct TabContainerElement {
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
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl TabContainerElement {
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

impl Element for TabContainerElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: the selected tab fills the container. Lay the child out
        // under the same constraints (the owner caches it), store its LOCAL
        // bounds at origin (0, 0), and return the child's size.
        if let Some(content) = self.content.first_mut() {
            let child_size = ctx.layout_child(content, constraints, true);
            self.bounds = Rect::new(Point::ZERO, child_size);
            constraints.constrain(child_size)
        } else {
            Size::ZERO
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

impl Lifecycle for TabContainerElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for TabContainerElement {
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
        id: ElementId,
    }

    impl View for TrackedView {
        type Element = TrackedElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackedElement {
                mount_count: self.mount_count.clone(),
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
        fn on_mount(&mut self, _ctx: &mut MountContext) {
            self.mount_count.fetch_add(1, Ordering::SeqCst);
        }

        fn on_unmount(&mut self, _ctx: &LifecycleContext) {
            self.unmount_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn test_tab_container_build_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs: Vec<Empty> = vec![];
        let container = TabContainer::new(0, tabs);
        let element = container.build(&mut ctx);

        assert_eq!(element.selected(), 0);
        assert_eq!(element.tab_count(), 0);
        assert!(!element.has_content());
    }

    #[test]
    fn test_tab_container_build_with_tabs() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs = vec![Empty, Empty, Empty];
        let container = TabContainer::new(1, tabs);
        let element = container.build(&mut ctx);

        assert_eq!(element.selected(), 1);
        assert_eq!(element.tab_count(), 3);
        assert!(element.has_content());
    }

    #[test]
    fn test_tab_container_clamp_selected() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // Selected index out of range
        let tabs = vec![Empty, Empty];
        let container = TabContainer::new(5, tabs);
        let element = container.build(&mut ctx);

        // Should clamp to last valid index
        assert_eq!(element.selected(), 1);
    }

    #[test]
    fn test_tab_container_lazy_mounting() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let mount_counts: Vec<_> = (0..3).map(|_| Arc::new(AtomicU32::new(0))).collect();
        let unmount_counts: Vec<_> = (0..3).map(|_| Arc::new(AtomicU32::new(0))).collect();

        let tabs: Vec<_> = (0..3)
            .map(|i| TrackedView {
                id: format!("tab_{}", i),
                mount_count: mount_counts[i].clone(),
                unmount_count: unmount_counts[i].clone(),
            })
            .collect();

        // Build with tab 0 selected
        let container = TabContainer::new(0, tabs);
        let mut element = container.build(&mut ctx);

        // Mount using Reconciler (traverses via children())
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Only tab 0 should be mounted
        assert_eq!(mount_counts[0].load(Ordering::SeqCst), 1);
        assert_eq!(mount_counts[1].load(Ordering::SeqCst), 0);
        assert_eq!(mount_counts[2].load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_tab_container_switch_lifecycle() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let tab0_mount = Arc::new(AtomicU32::new(0));
        let tab0_unmount = Arc::new(AtomicU32::new(0));
        let tab1_mount = Arc::new(AtomicU32::new(0));
        let tab1_unmount = Arc::new(AtomicU32::new(0));

        let tabs = vec![
            TrackedView {
                id: "tab_0".to_string(),
                mount_count: tab0_mount.clone(),
                unmount_count: tab0_unmount.clone(),
            },
            TrackedView {
                id: "tab_1".to_string(),
                mount_count: tab1_mount.clone(),
                unmount_count: tab1_unmount.clone(),
            },
        ];

        // Build with tab 0 selected
        let container0 = TabContainer::new(0, tabs.clone());
        let mut element = container0.build(&mut ctx);
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        assert_eq!(tab0_mount.load(Ordering::SeqCst), 1);
        assert_eq!(tab0_unmount.load(Ordering::SeqCst), 0);

        // Switch to tab 1
        let container1 = TabContainer::new(1, tabs);
        container1.rebuild(&mut element, &mut ctx);
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Tab 0 should be unmounted, tab 1 should be mounted
        assert_eq!(tab0_unmount.load(Ordering::SeqCst), 1);
        assert_eq!(tab1_mount.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_tab_container_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let tabs = vec![RectView::new().size(100.0, 50.0)];
        let container = TabContainer::new(0, tabs);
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
    fn test_tab_container_layout_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let tabs: Vec<Empty> = vec![];
        let container = TabContainer::new(0, tabs);
        let mut element = container.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size, Size::ZERO);
    }

    #[test]
    fn test_tab_container_unmount_all() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let unmount_count = Arc::new(AtomicU32::new(0));

        let tabs = vec![TrackedView {
            id: "tab_0".to_string(),
            mount_count: Arc::new(AtomicU32::new(0)),
            unmount_count: unmount_count.clone(),
        }];

        let container = TabContainer::new(0, tabs);
        let mut element = container.build(&mut ctx);
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Unmount entire container using Reconciler
        let runtime = mount_ctx.runtime_context().clone();
        Reconciler::unmount_tree(&mut element, &runtime);

        assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_tab_container_accessors() {
        let tabs = vec![Empty, Empty, Empty];
        let container = TabContainer::new(1, tabs);

        assert_eq!(container.selected(), 1);
        assert_eq!(container.tab_count(), 3);
    }

    #[test]
    fn test_tab_container_children_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs = vec![Empty, Empty, Empty];
        let container = TabContainer::new(1, tabs);
        let element = container.build(&mut ctx);

        // children() should expose the built content
        assert_eq!(Element::children(&element).len(), 1);
    }

    #[test]
    fn test_tab_container_children_empty_when_no_tabs() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs: Vec<Empty> = vec![];
        let container = TabContainer::new(0, tabs);
        let element = container.build(&mut ctx);

        // children() should be empty when no tabs
        assert_eq!(Element::children(&element).len(), 0);
    }

    #[test]
    fn test_tab_container_cached_child_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let tabs = vec![RectView::new().size(100.0, 50.0)];
        let container = TabContainer::new(0, tabs);
        let mut element = container.build(&mut build_ctx);

        // layout-v2: single-pass layout positions the child, so we read
        // cached_child_bounds directly afterward. The 100x50 RectView sizes
        // itself under the loose 200x200 constraints.
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // cached_child_bounds should return LOCAL bounds (relative to container)
        let cached = Element::cached_child_bounds(&element);
        assert_eq!(cached.len(), 1);
        // LOCAL bounds: origin at (0, 0), child's own size
        assert_eq!(cached[0].origin.x, 0.0);
        assert_eq!(cached[0].origin.y, 0.0);
        assert_eq!(cached[0].size.width, 100.0);
        assert_eq!(cached[0].size.height, 50.0);
    }

    #[test]
    fn test_tab_container_cached_child_bounds_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tabs: Vec<Empty> = vec![];
        let container = TabContainer::new(0, tabs);
        let element = container.build(&mut ctx);

        // cached_child_bounds should be empty when no content
        assert_eq!(Element::cached_child_bounds(&element).len(), 0);
    }
}
