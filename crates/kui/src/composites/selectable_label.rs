//! Read-only text label that supports selection + copy.
//!
//! `SelectableLabel` renders a [`TextView`] but registers as a focusable
//! element so the user can select-all and copy the text via the keyboard:
//!
//! - **Click** anywhere on the label focuses it.
//! - **Cmd/Ctrl + A** while focused selects the entire text.
//! - **Cmd/Ctrl + C** while focused copies the selected text to the clipboard
//!   provided by the host's [`ClipboardService`].
//! - **Escape** clears the selection.
//!
//! Partial drag selection is intentionally deferred to a later iteration;
//! whole-content copy already covers the common log-line / address /
//! error-message use cases.
//!
//! Accessibility: the label exposes [`AccessibilityRole::Text`].

use std::sync::Arc;

use crate::accessibility::{AccessibilityNode, AccessibilityRole, AccessibilityState};
use crate::app::ClipboardService;
use crate::component::interactive::InteractionBindings;
use crate::component::primitives::{TextElement, TextView};
use crate::component::{
    Accessible, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, Focusable, InputEvent, LayoutCtx, View,
};
use crate::input::{Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{BoxConstraints, Flexibility, Point, Rect, Size};
use crate::render::RenderContext;
use crate::state::Binding;
use crate::style::Color;

/// Default selection-overlay color (matches the TextField default tint).
const DEFAULT_SELECTION_COLOR: Color = Color::rgba(0x89, 0xb4, 0xfa, 0x66);

/// A focusable, selectable, read-only text label.
pub struct SelectableLabel {
    text: String,
    color: Option<Color>,
    font_size: Option<f32>,
    selection_color: Color,
}

impl SelectableLabel {
    /// Create a new label with the given content.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            color: None,
            font_size: None,
            selection_color: DEFAULT_SELECTION_COLOR,
        }
    }

    /// Override the text color.
    #[must_use]
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// Override the font size.
    #[must_use]
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    /// Override the selection-overlay tint.
    #[must_use]
    pub fn selection_color(mut self, color: Color) -> Self {
        self.selection_color = color;
        self
    }

    fn build_text_view(&self) -> TextView {
        let mut view = TextView::new(self.text.clone());
        if let Some(color) = self.color {
            view = view.color(color);
        }
        if let Some(size) = self.font_size {
            view = view.font_size(size);
        }
        view
    }
}

/// Element backing [`SelectableLabel`].
pub struct SelectableLabelElement {
    id: ElementId,
    text: String,
    selection_color: Color,
    children: [ElementNode; 1],
    child_bounds: [Rect; 1],
    child_size: Size,
    selected_all: Binding<bool>,
    focused: Binding<bool>,
    clipboard: Option<Arc<dyn ClipboardService>>,
    dirty: DirtyFlags,
}

impl SelectableLabelElement {
    fn copy_to_clipboard(&self) {
        if let Some(clipboard) = &self.clipboard {
            let _ = clipboard.write_text(&self.text);
        }
    }

    fn handle_keyboard(&mut self, event: &KeyboardEvent) -> EventOutcome {
        let KeyboardEvent::Pressed {
            key,
            modifiers,
            text,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };

        let cmd_or_ctrl = modifiers.super_key || modifiers.control;

        if cmd_or_ctrl {
            // Match by typed text rather than raw key so layouts that map A
            // somewhere else still trigger.
            let typed = text.as_deref().unwrap_or("");
            let pressed_a = typed.eq_ignore_ascii_case("a");
            let pressed_c = typed.eq_ignore_ascii_case("c");
            if pressed_a {
                self.selected_all.set(true);
                return EventOutcome::handled();
            }
            if pressed_c && self.selected_all.try_get().unwrap_or(false) {
                self.copy_to_clipboard();
                return EventOutcome::handled();
            }
        }

        if matches!(key, Key::Named(NamedKey::Escape)) {
            self.selected_all.set(false);
            return EventOutcome::handled();
        }

        EventOutcome::ignored()
    }
}

impl View for SelectableLabel {
    type Element = SelectableLabelElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let InteractionBindings {
            selected: Some(selected_all),
            focused: Some(focused),
            ..
        } = InteractionBindings::builder(ctx, id)
            .selected()
            .focused()
            .build()
        else {
            unreachable!("requested slots are always populated by the builder")
        };
        let clipboard = ctx.services().and_then(|s| s.clipboard().cloned());
        let child = ElementNode::new(self.build_text_view().build(ctx));
        SelectableLabelElement {
            id,
            text: self.text.clone(),
            selection_color: self.selection_color,
            children: [child],
            child_bounds: [Rect::ZERO],
            child_size: Size::ZERO,
            selected_all,
            focused,
            clipboard,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let new_view = self.build_text_view();
        let child_changed = if let Some(text_element) = element.children[0]
            .as_element_mut()
            .as_any_mut()
            .downcast_mut::<TextElement>()
        {
            new_view.rebuild(text_element, ctx)
        } else {
            element.children[0] = ElementNode::new(new_view.build(ctx));
            true
        };
        let changed = child_changed
            || element.text != self.text
            || element.selection_color != self.selection_color;
        element.text.clone_from(&self.text);
        element.selection_color = self.selection_color;
        // Clipboard service: snapshotted once at build. Only backfill
        // when the build-time lookup came up empty (services attached
        // late) — re-cloning the Arc on every rebuild is pure churn
        // (audit J11a).
        if element.clipboard.is_none() {
            element.clipboard = ctx.services().and_then(|s| s.clipboard().cloned());
        }
        element.dirty.clear_rebuild();
        changed
    }
}

impl Element for SelectableLabelElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: lay out the text child under the same constraints (the
        // owner caches it), then position it at the local origin filling our
        // own size. The label is a transparent wrapper around the text — its
        // size is the child's size.
        self.child_size = ctx.layout_child(&mut self.children[0], constraints, true);
        let own = constraints.constrain(self.child_size);
        self.child_bounds[0] = Rect::new(Point::ZERO, own);
        self.dirty.needs_layout = false;
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if self.selected_all.try_get().unwrap_or(false) {
            ctx.fill_rect(Rect::new(Point::ZERO, size), self.selection_color);
        }
        self.children[0].render_culled(ctx, size);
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

impl Focusable for SelectableLabelElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }
}

impl Accessible for SelectableLabelElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(AccessibilityRole::Text)
                .element_id(self.id)
                .name(self.text.clone())
                .state(AccessibilityState {
                    focused: self.focused.try_get().unwrap_or(false),
                    selected: self.selected_all.try_get().unwrap_or(false),
                    toggled: None,
                    expanded: None,
                    multiselectable: false,
                    disabled: false,
                }),
        )
    }
}

impl EventHandler for SelectableLabelElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::FocusGained { .. } => {
                self.focused.set(true);
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                self.selected_all.set(false);
                EventOutcome::handled()
            }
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
                if bounds.contains(Point::new(*x, *y)) {
                    self.selected_all.set(false);
                    EventOutcome::handled()
                } else {
                    EventOutcome::ignored()
                }
            }
            InputEvent::Keyboard { event, .. } => self.handle_keyboard(event),
            _ => EventOutcome::ignored(),
        }
    }
}
#[cfg(test)]
mod tests;
