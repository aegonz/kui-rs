//! Hyperlink composite.
//!
//! [`Link`] renders a focusable, clickable inline text run that exposes the
//! [`AccessibilityRole::Link`] role. It does not navigate by itself — the
//! caller supplies the action via [`Link::on_open`] (typical implementations
//! shell out to the host's `open`/`xdg-open`/`Start` command). The optional
//! `href` is metadata only; it is reported to assistive tech via the value
//! channel and is not validated or fetched here.
//!
//! # Keyboard
//!
//! - **Enter** or **Space** while focused activates the link.
//! - **Tab/Shift-Tab** moves focus across links like other focusables.
//!
//! # Visuals
//!
//! Defaults: accent-blue text with an underline. Override with [`Link::style`]
//! or [`Link::color`].

use std::sync::Arc;

use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
};
use crate::component::interactive::InteractionBindings;
use crate::component::primitives::TextView;
use crate::component::{
    Accessible, BuildContext, CommandContext, CommandProvider, DirtyFlags, Element, ElementNode,
    EventContext, EventHandler, EventOutcome, Focusable, InputEvent, View,
};
use crate::input::{Command, CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{BoxConstraints, Flexibility, LayoutCtx, Point, Rect, Size};
use crate::render::RenderContext;
use crate::state::Binding;
use crate::style::{Color, TextStyle};

/// Default link color (web-style accent blue, slightly desaturated for dark UIs).
const DEFAULT_LINK_COLOR: Color = Color::rgb(0x82, 0xaa, 0xff);

/// Type alias keeping the activation callback signature out of struct
/// declarations so clippy::type-complexity stays quiet.
type OnOpenFn = Arc<dyn Fn(&str) + Send + Sync>;

/// A semantic hyperlink composite.
pub struct Link {
    label: String,
    href: Option<String>,
    on_open: Option<OnOpenFn>,
    color: Option<Color>,
    underline: bool,
    font_size: Option<f32>,
    disabled: bool,
}

impl Link {
    /// Create a new link with the given visible label.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            href: None,
            on_open: None,
            color: None,
            underline: true,
            font_size: None,
            disabled: false,
        }
    }

    /// Attach a target URL/URI. Reported to AT as the link's value.
    #[must_use]
    pub fn href(mut self, href: impl Into<String>) -> Self {
        self.href = Some(href.into());
        self
    }

    /// Provide the activation callback. Called with the configured `href`
    /// (empty string when none was set).
    #[must_use]
    pub fn on_open<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.on_open = Some(Arc::new(f));
        self
    }

    /// Override the link text color.
    #[must_use]
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// Toggle the underline. Defaults to `true`.
    #[must_use]
    pub fn underline(mut self, underline: bool) -> Self {
        self.underline = underline;
        self
    }

    /// Override the font size.
    #[must_use]
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    /// Disable the link. Disabled links are not focusable and ignore input.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    fn build_text_view(&self) -> TextView {
        let mut style = TextStyle::default().color(self.color.unwrap_or(DEFAULT_LINK_COLOR));
        if self.underline {
            style = style.underline();
        }
        if let Some(size) = self.font_size {
            style.font_size = size;
        }
        TextView::new(self.label.clone()).style(style)
    }
}

/// Element backing [`Link`].
pub struct LinkElement {
    id: ElementId,
    label: String,
    href: Option<String>,
    on_open: Option<OnOpenFn>,
    disabled: bool,
    focused: Binding<bool>,
    focus_visible: Binding<bool>,
    hovered: Binding<bool>,
    children: [ElementNode; 1],
    child_bounds: [Rect; 1],
    child_size: Size,
    dirty: DirtyFlags,
}

impl LinkElement {
    fn activate(&self) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        if let Some(cb) = &self.on_open {
            cb(self.href.as_deref().unwrap_or(""));
        }
        EventOutcome::handled()
    }

    fn handle_keyboard(&self, event: &KeyboardEvent) -> EventOutcome {
        let KeyboardEvent::Pressed {
            key,
            repeat,
            modifiers,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        if *repeat || !modifiers.is_empty() {
            return EventOutcome::ignored();
        }
        if matches!(key, Key::Named(NamedKey::Enter | NamedKey::Space)) {
            return self.activate();
        }
        EventOutcome::ignored()
    }
}

impl View for Link {
    type Element = LinkElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let InteractionBindings {
            hovered: Some(hovered),
            focused: Some(focused),
            focus_visible: Some(focus_visible),
            ..
        } = InteractionBindings::builder(ctx, id)
            .hovered()
            .focused()
            .focus_visible()
            .build()
        else {
            unreachable!("requested slots are always populated by the builder")
        };
        let child = ElementNode::new(self.build_text_view().build(ctx));
        LinkElement {
            id,
            label: self.label.clone(),
            href: self.href.clone(),
            on_open: self.on_open.clone(),
            disabled: self.disabled,
            focused,
            focus_visible,
            hovered,
            children: [child],
            child_bounds: [Rect::ZERO],
            child_size: Size::ZERO,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let new_text_view = self.build_text_view();
        let child_changed = if let Some(text_element) = element.children[0]
            .as_element_mut()
            .as_any_mut()
            .downcast_mut::<crate::component::primitives::TextElement>()
        {
            new_text_view.rebuild(text_element, ctx)
        } else {
            element.children[0] = ElementNode::new(new_text_view.build(ctx));
            true
        };

        let changed = child_changed
            || element.label != self.label
            || element.href != self.href
            || element.disabled != self.disabled;
        element.label.clone_from(&self.label);
        element.href.clone_from(&self.href);
        element.on_open = self.on_open.clone();
        element.disabled = self.disabled;
        element.dirty.clear_rebuild();
        changed
    }
}

impl Element for LinkElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: measure the text child (the owner lays its subtree out
        // and caches it), record its LOCAL bounds at the origin, return its
        // size. The child fills the link, so the local rect spans the child.
        self.child_size = ctx.layout_child(&mut self.children[0], constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, self.child_size);
        self.dirty.needs_layout = false;
        constraints.constrain(self.child_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.children[0].render_culled(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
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

    fn cursor_style(&self) -> Option<CursorStyle> {
        Some(if self.disabled {
            CursorStyle::Default
        } else {
            CursorStyle::Pointer
        })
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

impl Focusable for LinkElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl CommandProvider for LinkElement {
    fn on_command(
        &mut self,
        command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if command.id() == Command::ACTIVATE_ID {
            self.activate()
        } else {
            EventOutcome::ignored()
        }
    }
}

impl Accessible for LinkElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::Link)
            .element_id(self.id)
            .name(self.label.clone())
            .state(AccessibilityState {
                focused: self.focused.try_get().unwrap_or(false),
                selected: false,
                toggled: None,
                expanded: None,
                multiselectable: false,
                disabled: self.disabled,
            });
        if let Some(href) = &self.href {
            node = node
                .value(href.clone())
                .payload(crate::accessibility::RolePayload::Link { href: href.clone() });
        }
        if !self.disabled {
            node = node
                .action(AccessibilityAction::Focus)
                .action(AccessibilityAction::Press);
        }
        Some(node)
    }

    fn accessibility_child_hidden(&self, index: usize) -> bool {
        // The visual TextView child renders the same string the link's
        // node already carries as its name — prune it from the a11y
        // projection so the label announces once (audit C-039 follow-on,
        // same shape as Disclosure). The child stays live for layout,
        // hit testing, and events.
        index == 0
    }
}

impl EventHandler for LinkElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::FocusGained { visible, .. } => {
                self.focused.set(true);
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                self.focus_visible.set(false);
                EventOutcome::handled()
            }
            InputEvent::FocusVisibilityChanged { visible, .. } => {
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::PointerEntered { .. } => {
                self.hovered.set(true);
                EventOutcome::handled()
            }
            InputEvent::MouseLeft { .. } => {
                self.hovered.set(false);
                EventOutcome::handled()
            }
            _ if self.disabled => EventOutcome::ignored(),
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } => {
                if *button != MouseButton::Left {
                    return EventOutcome::ignored();
                }
                let in_bounds = bounds.contains(Point::new(*x, *y));
                if *pressed && in_bounds {
                    EventOutcome::capture_current(ctx)
                } else if !*pressed && in_bounds {
                    self.activate()
                } else if !*pressed {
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
