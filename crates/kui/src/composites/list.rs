//! Semantic list with single-selection model + keyboard navigation.
//!
//! `List` is the eagerly-built counterpart to [`crate::composites::VirtualGrid`].
//! Use it when the row count is bounded (typically ≤ a few hundred) and you
//! want listbox semantics: a focusable container whose selection moves with
//! arrow keys and whose rows expose [`AccessibilityRole::ListItem`].
//!
//! For very large datasets where virtualization matters more than semantics,
//! prefer [`VirtualGrid`](crate::composites::VirtualGrid).
//!
//! # Keyboard
//!
//! - **Arrow Up / Down** — move selection one row.
//! - **Home / End** — jump to first / last row.
//! - **Enter / Space** — fire the activation callback for the selected row.
//!
//! # Selection
//!
//! Selection is one-of-N indexed by row position. A `Binding<Option<usize>>`
//! is required for keyboard nav to mutate state; if no binding is supplied the
//! list is display-only.

use std::sync::Arc;

use crate::accessibility::{AccessibilityNode, AccessibilityRole, AccessibilityState};
use crate::component::primitives::TextView;
use crate::component::{
    Accessible, AnyView, BuildContext, DirtyFlags, Element, ElementNode, EventContext,
    EventHandler, EventOutcome, Focusable, InputEvent, Lifecycle, RebuildOutcome, View,
};
use crate::input::{Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{BoxConstraints, Flexibility, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::state::Binding;
use crate::style::Color;

/// Type alias keeping clippy::type-complexity quiet for the activate callback.
type OnActivateFn = Arc<dyn Fn(usize) + Send + Sync>;

/// Default selection-row tint (subtle accent).
const DEFAULT_SELECTION_COLOR: Color = Color::rgba(0x89, 0xb4, 0xfa, 0x33);

/// A semantic list bound to a `Vec<T>`.
pub struct List<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    items: Vec<T>,
    row_builder: F,
    selection: Option<Binding<Option<usize>>>,
    spacing: f32,
    on_activate: Option<OnActivateFn>,
    accessibility_label: Option<String>,
    selection_color: Color,
}

impl<T, V, F> List<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    /// Create a display-only list of `items`. Use [`Self::selection`] to
    /// attach a selection model.
    pub fn new(items: Vec<T>, row_builder: F) -> Self {
        Self {
            items,
            row_builder,
            selection: None,
            spacing: 0.0,
            on_activate: None,
            accessibility_label: None,
            selection_color: DEFAULT_SELECTION_COLOR,
        }
    }

    /// Bind the single-selection model.
    #[must_use]
    pub fn selection(mut self, selection: Binding<Option<usize>>) -> Self {
        self.selection = Some(selection);
        self
    }

    /// Set inter-row vertical spacing.
    #[must_use]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Override the row-selection tint.
    #[must_use]
    pub fn selection_color(mut self, color: Color) -> Self {
        self.selection_color = color;
        self
    }

    /// Set an accessibility label for the list container.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Callback fired when the user activates the selected row (Enter/Space).
    /// Receives the activated row index.
    #[must_use]
    pub fn on_activate<G>(mut self, f: G) -> Self
    where
        G: Fn(usize) + Send + Sync + 'static,
    {
        self.on_activate = Some(Arc::new(f));
        self
    }

    fn row_view(&self, index: usize, item: &T, current_selection: Option<usize>) -> ListRow<V> {
        ListRow {
            index,
            selected: current_selection == Some(index),
            selection_color: self.selection_color,
            content: (self.row_builder)(item),
        }
    }
}

/// Per-row wrapper that carries selection state into the element tree.
pub struct ListRow<V: View> {
    index: usize,
    selected: bool,
    selection_color: Color,
    content: V,
}

impl<V: View> View for ListRow<V> {
    type Element = ListRowElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let child = self.content.build_any(ctx);
        ListRowElement {
            id,
            index: self.index,
            selected: self.selected,
            selection_color: self.selection_color,
            children: [child],
            child_bounds: [Rect::ZERO],
            child_size: Size::ZERO,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// The row's own fields are content. Its content is reconciled, so a
    /// write below it leaves the row clean and the content keeps its identity;
    /// a content of another element type is replaced, which is structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let own_changed = element.index != self.index
            || element.selected != self.selected
            || element.selection_color != self.selection_color;
        element.index = self.index;
        element.selected = self.selected;
        element.selection_color = self.selection_color;

        let (content, matched) = Reconciler::reconcile_any_with_outcome(
            &self.content,
            element.children[0].as_mut(),
            ctx,
        );
        let outcome = if matched {
            let own = if own_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(content)
        } else {
            let mut old = std::mem::replace(
                &mut element.children[0],
                Reconciler::build_settled(&self.content, ctx),
            );
            ctx.unmount_tree(old.as_mut());
            RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ListRow`].
pub struct ListRowElement {
    id: ElementId,
    index: usize,
    selected: bool,
    selection_color: Color,
    children: [ElementNode; 1],
    child_bounds: [Rect; 1],
    child_size: Size,
    dirty: DirtyFlags,
}

impl ListRowElement {
    /// Index this row holds within its parent list.
    #[inline]
    pub fn index(&self) -> usize {
        self.index
    }

    /// Whether this row is currently selected.
    #[inline]
    pub fn is_selected(&self) -> bool {
        self.selected
    }
}

impl Element for ListRowElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: measure + position the row's content in one shot, adopt
        // its size, and record its LOCAL bounds at the origin.
        self.child_size = ctx.layout_child(&mut self.children[0], constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, self.child_size);
        self.dirty.needs_layout = false;
        constraints.constrain(self.child_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if self.selected {
            ctx.fill_rect(Rect::new(Point::ZERO, size), self.selection_color);
        }
        self.children[0].render_culled(ctx, size);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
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

    fn flexibility(&self) -> Flexibility {
        Flexibility::Fixed
    }
}

impl Accessible for ListRowElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(AccessibilityRole::ListItem)
                .element_id(self.id)
                .state(AccessibilityState {
                    focused: false,
                    selected: self.selected,
                    toggled: None,
                    expanded: None,
                    multiselectable: false,
                    disabled: false,
                }),
        )
    }
}

impl<T, V, F> View for List<T, V, F>
where
    T: Clone + Send + 'static,
    V: View,
    F: Fn(&T) -> V + Clone + Send + 'static,
{
    type Element = ListElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let (current, selection_dependency) =
            self.selection.as_ref().map_or((None, None), |selection| {
                let target =
                    SubscriberTarget::for_element(id, ctx, crate::component::DirtyKind::Rebuild)
                        .with_accessibility();
                let (snapshot, dependency) = DirectDependency::subscribe(selection, target);
                (snapshot.flatten(), Some(dependency))
            });
        ListElement {
            id,
            row_count: self.items.len(),
            spacing: self.spacing,
            children: self
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| self.row_view(index, item, current).build_any(ctx))
                .collect(),
            child_bounds: Vec::new(),
            child_sizes: Vec::new(),
            selection: self.selection.clone(),
            selection_dependency,
            on_activate: self.on_activate.clone(),
            accessibility_label: self.accessibility_label.clone(),
            dirty: DirtyFlags::needs_rebuild(),
            focused: false,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Spacing and the accessibility label are content; a row-count change
    /// rebuilds every row and is structural. With the same count each row is
    /// reconciled, so its outcome merges into the list's and a write below a
    /// row leaves the list clean.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Rebuild)
                .with_accessibility();
        let (current, dependency_update) = DirectDependency::prepare_optional_read(
            element.selection_dependency.as_ref(),
            self.selection.as_ref(),
            target,
        );
        let current = current.flatten().flatten();
        let label_changed = element.accessibility_label != self.accessibility_label;
        let own_changed = element.spacing != self.spacing || label_changed;
        element.row_count = self.items.len();
        element.spacing = self.spacing;
        element.selection = self.selection.clone();
        element.on_activate = self.on_activate.clone();
        if label_changed {
            element
                .accessibility_label
                .clone_from(&self.accessibility_label);
        }

        let mut outcome = if own_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        if element.children.len() == self.items.len() {
            for (index, (slot, item)) in element.children.iter_mut().zip(&self.items).enumerate() {
                // Reconcile skips a clean row before it reads the row's view,
                // so the skip is taken here and that view is never built: a
                // write below one row describes that row alone.
                if !slot.any_dirty() {
                    crate::metrics::metrics().inc_dirty_skip();
                    continue;
                }
                let row = self.row_view(index, item, current);
                let (row_outcome, matched) =
                    Reconciler::reconcile_any_with_outcome(&row, slot.as_mut(), ctx);
                debug_assert!(matched, "every row view has the one row element type");
                outcome = outcome.merge(row_outcome);
            }
        } else {
            let new_children = self
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    Reconciler::build_settled(&self.row_view(index, item, current), ctx)
                })
                .collect();
            ctx.unmount_trees(element.children.iter_mut().map(ElementNode::as_mut));
            element.children = new_children;
            element.child_bounds.clear();
            element.child_sizes.clear();
            outcome = RebuildOutcome::StructureChanged;
        }

        element.dirty.clear_rebuild();
        dependency_update.commit(&mut element.selection_dependency);
        outcome
    }
}

/// Element backing [`List`].
pub struct ListElement {
    id: ElementId,
    row_count: usize,
    spacing: f32,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    child_sizes: Vec<Size>,
    selection: Option<Binding<Option<usize>>>,
    selection_dependency: Option<DirectDependency>,
    on_activate: Option<OnActivateFn>,
    accessibility_label: Option<String>,
    dirty: DirtyFlags,
    focused: bool,
}

impl ListElement {
    fn move_selection(&self, delta: i32) -> EventOutcome {
        let Some(binding) = &self.selection else {
            return EventOutcome::ignored();
        };
        if self.row_count == 0 {
            return EventOutcome::ignored();
        }
        let current = binding.try_get().flatten();
        let last = self.row_count.saturating_sub(1);
        let next = match (current, delta) {
            (None, d) if d > 0 => 0,
            (None, _) => last,
            (Some(idx), d) => {
                let signed = idx as i32 + d;
                signed.clamp(0, last as i32) as usize
            }
        };
        binding.set(Some(next));
        EventOutcome::handled()
    }

    fn jump_selection(&self, to_first: bool) -> EventOutcome {
        let Some(binding) = &self.selection else {
            return EventOutcome::ignored();
        };
        if self.row_count == 0 {
            return EventOutcome::ignored();
        }
        let target = if to_first {
            0
        } else {
            self.row_count.saturating_sub(1)
        };
        binding.set(Some(target));
        EventOutcome::handled()
    }

    fn activate_selected(&self) -> EventOutcome {
        let Some(binding) = &self.selection else {
            return EventOutcome::ignored();
        };
        if let Some(idx) = binding.try_get().flatten()
            && let Some(cb) = &self.on_activate
        {
            cb(idx);
            return EventOutcome::handled();
        }
        EventOutcome::ignored()
    }

    fn handle_keyboard(&mut self, event: &KeyboardEvent) -> EventOutcome {
        let KeyboardEvent::Pressed {
            key,
            modifiers,
            repeat,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        if !modifiers.shift && !modifiers.control && !modifiers.alt && !modifiers.super_key {
            // proceed
        } else if !(modifiers.shift
            && matches!(key, Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown)))
        {
            // Allow Shift+Arrow as a future range-extend gesture; everything
            // else with modifiers passes through.
            return EventOutcome::ignored();
        }
        if *repeat && !matches!(key, Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown)) {
            return EventOutcome::ignored();
        }
        match key {
            Key::Named(NamedKey::ArrowDown) => self.move_selection(1),
            Key::Named(NamedKey::ArrowUp) => self.move_selection(-1),
            Key::Named(NamedKey::Home) => self.jump_selection(true),
            Key::Named(NamedKey::End) => self.jump_selection(false),
            Key::Named(NamedKey::Enter | NamedKey::Space) => self.activate_selected(),
            _ => EventOutcome::ignored(),
        }
    }

    fn select_at_pointer(&self, x: f32, y: f32, bounds: Rect) -> EventOutcome {
        let Some(binding) = &self.selection else {
            return EventOutcome::ignored();
        };
        let local_y = y - bounds.origin.y;
        for (idx, row_bounds) in self.child_bounds.iter().enumerate() {
            if local_y >= row_bounds.origin.y && local_y <= row_bounds.bottom() {
                let local_x = x - bounds.origin.x;
                if local_x >= row_bounds.origin.x && local_x <= row_bounds.right() {
                    binding.set(Some(idx));
                    return EventOutcome::handled();
                }
            }
        }
        EventOutcome::ignored()
    }
}

impl Element for ListElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: measure every row (the owner lays out + caches each row's
        // subtree), accumulate the vertical stack size, then position rows into
        // `child_bounds`. Rows are measured under the container's own incoming
        // constraints, exactly as the legacy two-phase pass did.
        self.child_sizes.clear();
        self.child_sizes.reserve(self.children.len());
        let count = self.children.len();
        let mut total_height = 0.0_f32;
        let mut max_width = 0.0_f32;
        for (i, child) in self.children.iter_mut().enumerate() {
            let size = ctx.layout_child(child, constraints, true);
            self.child_sizes.push(size);
            max_width = max_width.max(size.width);
            total_height += size.height;
            if i + 1 < count {
                total_height += self.spacing;
            }
        }
        self.dirty.needs_layout = false;

        let own = constraints.constrain(Size::new(max_width, total_height));

        // Position each row vertically. Row width matches the container's own
        // resolved width (was `bounds.size.width` in `layout_children`, which the
        // container was laid out at), never narrower than the row's own width.
        self.child_bounds.clear();
        self.child_bounds.reserve(count);
        let mut y = 0.0_f32;
        for i in 0..count {
            let size = self.child_sizes.get(i).copied().unwrap_or(Size::ZERO);
            let row_local = Rect::from_xywh(0.0, y, own.width.max(size.width), size.height);
            self.child_bounds.push(row_local);
            y += size.height + self.spacing;
        }

        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        for (i, child) in self.children.iter().enumerate() {
            let row_bounds = self.child_bounds.get(i).copied().unwrap_or(Rect::ZERO);
            ctx.push_transform(crate::layout::Transform2D::from_translation(
                row_bounds.origin,
            ));
            child.render_culled(ctx, row_bounds.size);
            ctx.pop_transform();
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn flexibility(&self) -> Flexibility {
        Flexibility::Fixed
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
}

impl Lifecycle for ListElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        if let Some(dependency) = &mut self.selection_dependency {
            dependency.detach();
        }
    }
}

impl Focusable for ListElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }
}

impl Accessible for ListElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::List)
            .element_id(self.id)
            .state(AccessibilityState {
                focused: self.focused,
                selected: false,
                toggled: None,
                expanded: None,
                multiselectable: false,
                disabled: false,
            });
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        Some(node)
    }
}

/// Convenience constructor: text-only list backed by stringy items.
#[must_use]
pub fn text_list<S: Into<String> + Clone + Send + 'static>(
    items: Vec<S>,
) -> List<S, TextView, fn(&S) -> TextView> {
    fn build_row<S: Into<String> + Clone>(item: &S) -> TextView {
        TextView::new(item.clone().into())
    }
    List::new(items, build_row::<S>)
}

impl EventHandler for ListElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::FocusGained { .. } => {
                self.focused = true;
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused = false;
                EventOutcome::handled()
            }
            InputEvent::Keyboard { event, .. } => self.handle_keyboard(event),
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } => {
                if *button != MouseButton::Left || !*pressed {
                    return EventOutcome::ignored();
                }
                self.select_at_pointer(*x, *y, bounds)
            }
            _ => EventOutcome::ignored(),
        }
    }
}
#[cfg(test)]
mod tests;
