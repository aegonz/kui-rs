//! Helpers shared across the reconciler test submodules.

#![allow(dead_code)]

pub(super) use super::super::*;

pub(super) use crate::component::{
    AnyView, BuildContext, Element, Empty, LayoutCtx, Lifecycle, RectView, View,
};
pub(super) use crate::environment::Environment;
pub(super) use crate::interaction::ElementId;
pub(super) use crate::layout::{BoxConstraints, Size};
pub(super) use crate::lifecycle::LifecycleContext;
pub(super) use crate::render::RenderContext;
pub(super) use std::sync::Arc;
pub(super) use std::sync::atomic::{AtomicU32, Ordering};

/// Create a test mount context (doesn't require a full runtime).
pub(super) fn test_mount_context() -> MountContext {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    MountContext::new(runtime.handle().clone(), h.scheduler)
}

// Test view with lifecycle tracking
pub(super) struct TrackedView {
    pub(super) id: u32,
    pub(super) mount_count: Arc<AtomicU32>,
    pub(super) unmount_count: Arc<AtomicU32>,
}

impl TrackedView {
    pub(super) fn new(id: u32, mount_count: Arc<AtomicU32>, unmount_count: Arc<AtomicU32>) -> Self {
        Self {
            id,
            mount_count,
            unmount_count,
        }
    }
}

pub(super) struct TrackedElement {
    pub(super) element_id: ElementId,
    pub(super) id: u32,
    pub(super) mount_count: Arc<AtomicU32>,
    pub(super) unmount_count: Arc<AtomicU32>,
    /// Whether this element needs mounting (first mount or after unmount).
    pub(super) needs_mount: bool,
}

impl View for TrackedView {
    type Element = TrackedElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        TrackedElement {
            element_id: ElementId::new(),
            id: self.id,
            mount_count: self.mount_count.clone(),
            unmount_count: self.unmount_count.clone(),
            needs_mount: true,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.id != self.id;
        element.id = self.id;
        // Note: we don't set needs_mount here - this element has no dynamic children
        changed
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
        self.element_id
    }
}

pub(super) struct RawLifecycleView {
    pub(super) id: u32,
    pub(super) mount_count: Arc<AtomicU32>,
    pub(super) unmount_count: Arc<AtomicU32>,
}

impl RawLifecycleView {
    pub(super) fn new(id: u32, mount_count: Arc<AtomicU32>, unmount_count: Arc<AtomicU32>) -> Self {
        Self {
            id,
            mount_count,
            unmount_count,
        }
    }
}

pub(super) struct RawLifecycleElement {
    pub(super) element_id: ElementId,
    pub(super) id: u32,
    pub(super) mount_count: Arc<AtomicU32>,
    pub(super) unmount_count: Arc<AtomicU32>,
}

impl View for RawLifecycleView {
    type Element = RawLifecycleElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        RawLifecycleElement {
            element_id: ElementId::new(),
            id: self.id,
            mount_count: self.mount_count.clone(),
            unmount_count: self.unmount_count.clone(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.id != self.id;
        element.id = self.id;
        changed
    }
}

impl Element for RawLifecycleElement {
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
        self.element_id
    }
}

pub(super) struct ForwardingParentView {
    pub(super) show_child: bool,
    pub(super) child: RawLifecycleView,
}

impl ForwardingParentView {
    pub(super) fn new(show_child: bool, child: RawLifecycleView) -> Self {
        Self { show_child, child }
    }
}

pub(super) struct ForwardingParentElement {
    pub(super) element_id: ElementId,
    pub(super) show_child: bool,
    pub(super) children: Vec<ElementNode>,
}

impl View for ForwardingParentView {
    type Element = ForwardingParentElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let children = if self.show_child {
            vec![self.child.build_any(ctx)]
        } else {
            Vec::new()
        };
        ForwardingParentElement {
            element_id: ElementId::new(),
            show_child: self.show_child,
            children,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        match (element.show_child, self.show_child) {
            (false, true) => element.children.push(self.child.build_any(ctx)),
            (true, false) => {
                if let Some(mut child) = element.children.pop() {
                    let runtime = ctx.runtime_context().cloned().unwrap_or_else(|| {
                        crate::lifecycle::RuntimeContext::new(tokio::runtime::Handle::current())
                    });
                    Reconciler::unmount_tree(child.as_mut(), &runtime);
                }
            }
            (true, true) => {
                let _ = Reconciler::reconcile_any(&self.child, element.children[0].as_mut(), ctx);
            }
            (false, false) => {}
        }
        let changed = element.show_child != self.show_child;
        element.show_child = self.show_child;
        changed
    }
}

impl Element for ForwardingParentElement {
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }
}

// --- Test fakes moved from type_mismatch.rs (DirtyTracking pair) ---
pub(super) struct DirtyTrackingView {
    pub(super) value: i32,
}

pub(super) struct DirtyTrackingElement {
    pub(super) element_id: ElementId,
    pub(super) value: i32,
    pub(super) dirty: crate::component::DirtyFlags,
}

impl View for DirtyTrackingView {
    type Element = DirtyTrackingElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        DirtyTrackingElement {
            element_id: ElementId::new(),
            value: self.value,
            // Elements start dirty on creation
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.value != self.value;
        element.value = self.value;
        changed
    }
}

impl Element for DirtyTrackingElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }
}

/// A view whose element keeps no dirty flags and counts its rebuilds. Its one
/// child keeps flags.
pub(super) struct FlaglessView {
    pub(super) id: ElementId,
    pub(super) rebuilds: Arc<AtomicU32>,
}

pub(super) struct FlaglessElement {
    id: ElementId,
    child: [ElementNode; 1],
}

impl FlaglessView {
    const CHILD: ReactiveView = ReactiveView { value: 1, id: None };
}

impl View for FlaglessView {
    type Element = FlaglessElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FlaglessElement {
            id: self.id,
            child: [ElementNode::new(Self::CHILD.build(ctx))],
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuilds.fetch_add(1, Ordering::Relaxed);
        Reconciler::reconcile_any(&Self::CHILD, element.child[0].as_mut(), ctx).0
    }
}

impl Element for FlaglessElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn children(&self) -> &[ElementNode] {
        &self.child
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.child
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

// --- Test fakes moved from dirty_propagation.rs (Reactive pair) ---
pub(super) struct ReactiveElement {
    pub(super) id: ElementId,
    pub(super) value: i32,
    pub(super) dirty: crate::component::DirtyFlags,
}

impl Element for ReactiveElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn dirty_flags(&self) -> crate::component::DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
        Some(&mut self.dirty)
    }
}

pub(super) struct ReactiveView {
    pub(super) value: i32,
    /// Existing element ID to reuse (for rebuild tests).
    pub(super) id: Option<ElementId>,
}

impl View for ReactiveView {
    type Element = ReactiveElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ReactiveElement {
            id: self.id.unwrap_or_default(),
            value: self.value,
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.value != self.value;
        element.value = self.value;
        changed
    }
}
