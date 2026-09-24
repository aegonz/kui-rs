//! Retained semantic hosts for realized Table headers and body cells.
//!
//! These wrappers are keyed by the same recycler identities as their visual
//! content. Their `ElementId`s therefore follow stable row/column keys rather
//! than physical slots, while the number of hosts remains bounded by retained
//! cells, retained headers, and explicit pins.

use std::sync::Arc;

use kui::accessibility::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityNode, AccessibilityRole,
    AccessibilitySortDirection, AccessibilityState, RolePayload,
};
use kui::component::{
    Accessible, AnyView, BuildContext, DirtyFlags, Element, ElementNode, LayoutCtx, Lifecycle,
    RebuildOutcome, View,
};
use kui::composites::TableIndex;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::render::RenderContext;

pub(crate) trait SemanticBehaviorState: Send + Sync + 'static {
    fn is_selected(&self) -> bool;
    fn is_active(&self) -> bool;
    fn is_action_available(&self) -> bool;
    fn invoke_action(&self) -> bool;
}

#[derive(Clone)]
pub(crate) struct SemanticBehavior {
    state: Arc<dyn SemanticBehaviorState>,
}

impl SemanticBehavior {
    pub(crate) fn new(state: impl SemanticBehaviorState) -> Self {
        Self {
            state: Arc::new(state),
        }
    }

    fn is_selected(&self) -> bool {
        self.state.is_selected()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.state.is_active()
    }

    fn is_action_available(&self) -> bool {
        self.state.is_action_available()
    }

    fn invoke_action(&self) -> bool {
        self.state.invoke_action()
    }

    fn same_state(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }
}

#[derive(Clone)]
pub(crate) struct TableCellSemantics {
    pub(crate) role: AccessibilityRole,
    pub(crate) row: TableIndex,
    pub(crate) column: TableIndex,
    pub(crate) label: Arc<str>,
    pub(crate) value: Arc<str>,
    pub(crate) sort: Option<AccessibilitySortDirection>,
    pub(crate) capability_value: Option<Arc<str>>,
    pub(crate) behavior: Option<SemanticBehavior>,
}

impl TableCellSemantics {
    fn same_state(&self, other: &Self) -> bool {
        self.role == other.role
            && self.row == other.row
            && self.column == other.column
            && self.label == other.label
            && self.value == other.value
            && self.sort == other.sort
            && self.capability_value == other.capability_value
            && match (&self.behavior, &other.behavior) {
                (Some(left), Some(right)) => left.same_state(right),
                (None, None) => true,
                (Some(_), None) | (None, Some(_)) => false,
            }
    }
}

pub(crate) struct TableCellView {
    content: Box<dyn AnyView>,
    semantics: TableCellSemantics,
}

impl TableCellView {
    pub(crate) fn new(content: Box<dyn AnyView>, semantics: TableCellSemantics) -> Self {
        Self { content, semantics }
    }
}

impl View for TableCellView {
    type Element = TableCellElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        TableCellElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: [Rect::ZERO],
            semantics: self.semantics.clone(),
            mount_ctx: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let semantic_change = !element.semantics.same_state(&self.semantics);
        element.semantics = self.semantics.clone();
        let child = if let Some(outcome) = self.content.rebuild_any(element.child.as_mut(), ctx) {
            outcome
        } else {
            let mut replacement = self.content.build_any(ctx);
            if let Some(mount) = element.mount_ctx.as_mut() {
                mount.mount_tree(replacement.as_mut());
            }
            let mut retired = std::mem::replace(&mut element.child, replacement);
            ctx.unmount_tree(retired.as_mut());
            RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        let own = if semantic_change {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child)
    }
}

pub(crate) struct TableCellElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: [Rect; 1],
    semantics: TableCellSemantics,
    mount_ctx: Option<MountContext>,
    dirty: DirtyFlags,
}

impl Element for TableCellElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = constraints.constrain(ctx.layout_child(&mut self.child, constraints, true));
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        self.dirty.clear_layout();
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.child.render_culled(ctx, size);
    }

    fn min_intrinsic_width(&self, height: f32) -> f32 {
        self.child.min_intrinsic_width(height)
    }

    fn max_intrinsic_width(&self, height: f32) -> f32 {
        self.child.max_intrinsic_width(height)
    }

    fn min_intrinsic_height(&self, width: f32) -> f32 {
        self.child.min_intrinsic_height(width)
    }

    fn max_intrinsic_height(&self, width: f32) -> f32 {
        self.child.max_intrinsic_height(width)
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

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        if index == 0 {
            self.child_bounds[0] = bounds;
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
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
}

impl Lifecycle for TableCellElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.mount_ctx = None;
    }
}

impl Accessible for TableCellElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let state = AccessibilityState {
            focused: self
                .semantics
                .behavior
                .as_ref()
                .is_some_and(SemanticBehavior::is_active),
            selected: self
                .semantics
                .behavior
                .as_ref()
                .is_some_and(SemanticBehavior::is_selected),
            ..AccessibilityState::default()
        };
        let mut node = AccessibilityNode::new(self.semantics.role)
            .element_id(self.id)
            .name(self.semantics.label.to_string())
            .value(
                self.semantics
                    .capability_value
                    .as_deref()
                    .unwrap_or(&self.semantics.value)
                    .to_string(),
            )
            .state(state)
            .payload(
                RolePayload::table_cell(
                    self.semantics.row.get(),
                    self.semantics.column.get(),
                    1,
                    1,
                    self.semantics.sort,
                )
                .expect("Table semantic hosts always use nonzero spans"),
            );
        if self
            .semantics
            .behavior
            .as_ref()
            .is_some_and(SemanticBehavior::is_action_available)
        {
            node = node.action(AccessibilityAction::Press);
        }
        Some(node)
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> kui::component::EventOutcome {
        if !matches!(request, AccessibilityActionRequest::Press) {
            return kui::component::EventOutcome::ignored();
        }
        self.semantics
            .behavior
            .as_ref()
            .filter(|behavior| behavior.is_action_available() && behavior.invoke_action())
            .map_or_else(kui::component::EventOutcome::ignored, |_| {
                kui::component::EventOutcome::handled()
            })
    }

    fn accessibility_child_hidden(&self, index: usize) -> bool {
        index == 0 && self.semantics.role == AccessibilityRole::ColumnHeader
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    struct TestSemanticBehavior {
        selected: Arc<AtomicBool>,
        active: Arc<AtomicBool>,
        available: Arc<AtomicBool>,
        invocations: Arc<AtomicUsize>,
    }

    impl SemanticBehaviorState for TestSemanticBehavior {
        fn is_selected(&self) -> bool {
            self.selected.load(Ordering::Relaxed)
        }

        fn is_active(&self) -> bool {
            self.active.load(Ordering::Relaxed)
        }

        fn is_action_available(&self) -> bool {
            self.available.load(Ordering::Relaxed)
        }

        fn invoke_action(&self) -> bool {
            self.invocations.fetch_add(1, Ordering::Relaxed);
            true
        }
    }

    #[test]
    fn one_erased_semantic_behavior_drives_live_state_and_action() {
        let selected = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(false));
        let available = Arc::new(AtomicBool::new(false));
        let invocations = Arc::new(AtomicUsize::new(0));
        let behavior = SemanticBehavior::new(TestSemanticBehavior {
            selected: Arc::clone(&selected),
            active: Arc::clone(&active),
            available: Arc::clone(&available),
            invocations: Arc::clone(&invocations),
        });

        assert_eq!(
            std::mem::size_of::<SemanticBehavior>(),
            std::mem::size_of::<Arc<dyn SemanticBehaviorState>>()
        );
        assert!(!behavior.is_selected());
        assert!(!behavior.is_active());
        assert!(!behavior.is_action_available());

        selected.store(true, Ordering::Relaxed);
        active.store(true, Ordering::Relaxed);
        available.store(true, Ordering::Relaxed);

        assert!(behavior.is_selected());
        assert!(behavior.is_active());
        assert!(behavior.is_action_available());
        assert!(behavior.invoke_action());
        assert_eq!(invocations.load(Ordering::Relaxed), 1);

        let cloned = behavior.clone();
        assert!(behavior.same_state(&cloned));
    }

    #[test]
    fn table_cell_semantics_store_one_behavior_handle() {
        fn assert_one_handle(semantics: &TableCellSemantics) {
            let _: &Option<SemanticBehavior> = &semantics.behavior;
        }

        let _ = assert_one_handle;
    }

    #[test]
    fn table_cell_element_uses_fixed_child_bounds_storage() {
        fn assert_fixed_storage(element: &TableCellElement) {
            let _: &[Rect; 1] = &element.child_bounds;
        }

        let _ = assert_fixed_storage;
    }
}
