//! Checkbox composite component.
//!
//! A focusable, keyboard-accessible (Space toggles), styleable square that
//! reflects a `bool`. Browser/SwiftUI/Flutter parity:
//!
//! - Click/tap inside bounds toggles the binding.
//! - Space (when focused) toggles. `Enter` does NOT toggle — that key is
//!   reserved for form submit, matching HTML's `<input type=checkbox>`.
//! - Focus ring rendered via the focused-state shadow stack so it composes
//!   outside the box's bounds without parents needing to pad.
//! - Per-state styling: hovered / pressed / focused / checked / disabled.
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::Checkbox;
//!
//! Checkbox::new(stay_signed_in)
//!     .style(theme.checkbox())
//!     .with_label("Stay signed in on this device")
//! ```
//!
//! # Indeterminate state
//!
//! Not yet supported. HTML's `indeterminate` is a JS-only property (not
//! a reflected attribute); KUI's binding is `Binding<bool>`. A future
//! `Binding<CheckState>` enum could model `Unchecked | Checked |
//! Indeterminate` without changing the API surface.

use crate::component::ElementNode;
use std::sync::Arc;

use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
};
use crate::component::interactive::InteractionBindings;
use crate::component::primitives::TextView;
use crate::component::{
    Accessible, BuildContext, CommandContext, CommandProvider, DirtyFlags, Element, EventContext,
    EventHandler, EventOutcome, Focusable, HStack, InputEvent, InteractionModifiers, Lifecycle,
    View,
};
use crate::gesture::PointerId;
use crate::input::{Command, CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{
    ElementId, FocusBehavior, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
};
use crate::layout::{BoxConstraints, CornerRadii, Flexibility, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::render::{BoxStyle, RenderContext};
use crate::state::Binding;
use crate::style::{Color, Shadow, Stroke};

/// Per-state styling for [`Checkbox`].
#[derive(Debug, Clone, PartialEq)]
pub struct CheckboxStyle {
    /// Box dimensions.
    pub size: Size,
    /// Corner radius for the box.
    pub corner_radius: f32,
    /// Background when unchecked + idle.
    pub background: Color,
    /// Background when unchecked + hovered.
    pub background_hovered: Color,
    /// Background when disabled.
    pub background_disabled: Color,
    /// Background when checked + idle.
    pub background_checked: Color,
    /// Background when checked + hovered.
    pub background_checked_hovered: Color,
    /// Border when unchecked + idle.
    pub border: Stroke,
    /// Border when unchecked + hovered.
    pub border_hovered: Stroke,
    /// Border when focused (visible focus only).
    pub border_focused: Stroke,
    /// Border when checked.
    pub border_checked: Stroke,
    /// Border when disabled.
    pub border_disabled: Stroke,
    /// Color of the checkmark glyph.
    pub check_color: Color,
    /// Stroke width for the checkmark glyph (logical pixels).
    pub check_stroke_width: f32,
    /// Idle / hovered shadow stack.
    pub shadows: Vec<Shadow>,
    /// Focus ring shadow — typically a single soft outset shadow rendered
    /// only when `focus_visible == true`. Stacks under the box, so the
    /// ring extends outside `bounds` without being clipped by parents.
    pub shadow_focused: Vec<Shadow>,
}

impl Default for CheckboxStyle {
    fn default() -> Self {
        Self {
            size: Size::new(14.0, 14.0),
            corner_radius: 3.0,
            background: Color::rgb(0x18, 0x18, 0x25),
            background_hovered: Color::rgb(0x1f, 0x1f, 0x2e),
            background_disabled: Color::rgb(0x11, 0x11, 0x1b),
            background_checked: Color::rgb(0x89, 0xb4, 0xfa),
            background_checked_hovered: Color::rgb(0x9a, 0xc1, 0xff),
            border: Stroke::new(Color::rgb(0x6c, 0x70, 0x86), 1.0),
            border_hovered: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            border_focused: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            border_checked: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            border_disabled: Stroke::new(Color::rgb(0x45, 0x47, 0x5a), 1.0),
            check_color: Color::rgb(0x11, 0x11, 0x1b),
            check_stroke_width: 1.5,
            shadows: Vec::new(),
            shadow_focused: vec![Shadow::ring(2.0, Color::rgba(0x89, 0xb4, 0xfa, 0x4d))],
        }
    }
}

impl CheckboxStyle {
    /// Create a default checkbox style.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// A checkbox view bound to `Binding<bool>`.
pub struct Checkbox {
    checked: Binding<bool>,
    style: CheckboxStyle,
    disabled: bool,
    on_toggle: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    accessibility_label: Option<String>,
}

impl Checkbox {
    /// Create a new checkbox bound to `checked`.
    pub fn new(checked: Binding<bool>) -> Self {
        Self {
            checked,
            style: CheckboxStyle::default(),
            disabled: false,
            on_toggle: None,
            accessibility_label: None,
        }
    }

    /// Apply a custom style.
    ///
    /// Fields the caller leaves at `CheckboxStyle::default()` baseline
    /// inherit from the active `KuiControlTheme`. Only fields the caller
    /// explicitly changes from baseline win over the theme.
    #[must_use]
    pub fn style(mut self, style: CheckboxStyle) -> Self {
        self.style = style;
        self
    }

    /// Disable the checkbox (no toggle on click or keyboard, no focus).
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Add a callback fired with the new state after each toggle.
    #[must_use]
    pub fn on_toggle<F: Fn(bool) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_toggle = Some(Arc::new(f));
        self
    }

    /// Set an accessibility label for the checkbox.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Resolve the effective style at build time. Starts from the theme
    /// (or `CheckboxStyle::default()` if no theme is installed), then
    /// overrides any field the caller has changed from baseline via
    /// `.style(...)`. Selective merge — same pattern as `Button`.
    fn resolve_style(&self, ctx: &BuildContext) -> CheckboxStyle {
        let mut resolved = ctx
            .control_theme()
            .map(|theme| theme.checkbox_with_context(&ctx.style_context()))
            .unwrap_or_default();

        let baseline = CheckboxStyle::default();
        if self.style.size != baseline.size {
            resolved.size = self.style.size;
        }
        if self.style.corner_radius != baseline.corner_radius {
            resolved.corner_radius = self.style.corner_radius;
        }
        if self.style.background != baseline.background {
            resolved.background = self.style.background;
        }
        if self.style.background_hovered != baseline.background_hovered {
            resolved.background_hovered = self.style.background_hovered;
        }
        if self.style.background_disabled != baseline.background_disabled {
            resolved.background_disabled = self.style.background_disabled;
        }
        if self.style.background_checked != baseline.background_checked {
            resolved.background_checked = self.style.background_checked;
        }
        if self.style.background_checked_hovered != baseline.background_checked_hovered {
            resolved.background_checked_hovered = self.style.background_checked_hovered;
        }
        if self.style.border != baseline.border {
            resolved.border = self.style.border;
        }
        if self.style.border_hovered != baseline.border_hovered {
            resolved.border_hovered = self.style.border_hovered;
        }
        if self.style.border_focused != baseline.border_focused {
            resolved.border_focused = self.style.border_focused;
        }
        if self.style.border_checked != baseline.border_checked {
            resolved.border_checked = self.style.border_checked;
        }
        if self.style.border_disabled != baseline.border_disabled {
            resolved.border_disabled = self.style.border_disabled;
        }
        if self.style.check_color != baseline.check_color {
            resolved.check_color = self.style.check_color;
        }
        if self.style.check_stroke_width != baseline.check_stroke_width {
            resolved.check_stroke_width = self.style.check_stroke_width;
        }
        if self.style.shadows != baseline.shadows {
            resolved.shadows = self.style.shadows.clone();
        }
        if self.style.shadow_focused != baseline.shadow_focused {
            resolved.shadow_focused = self.style.shadow_focused.clone();
        }
        resolved
    }

    /// Compose the checkbox with a label so that clicking either the box
    /// or the label toggles. The bare [`Checkbox`] stays composable for
    /// table cells and headers; this helper covers the common case of an
    /// inline labelled checkbox (browser parity for `<label><input>...`).
    ///
    /// Focus and keyboard remain on the box itself; the label is purely a
    /// click-target extension.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> CheckboxWithLabel {
        let text = label.into();
        if self.accessibility_label.is_none() {
            self.accessibility_label = Some(text.clone());
        }
        let label_color = Color::rgb(0xa6, 0xad, 0xc8);
        let font_size = 13.0;
        let label_view = TextView::new(text.clone())
            .font_size(font_size)
            .color(label_color);
        let checked = self.checked.clone();
        let on_toggle = self.on_toggle.clone();
        let disabled = self.disabled;
        let label_text = text;
        CheckboxWithLabel {
            inner: HStack::new((self, label_view))
                .spacing(8.0)
                .on_tap(move || {
                    if disabled {
                        return;
                    }
                    let next = !checked.try_get().unwrap_or(false);
                    checked.set(next);
                    if let Some(cb) = &on_toggle {
                        cb(next);
                    }
                })
                .cursor_style(if disabled {
                    CursorStyle::NotAllowed
                } else {
                    CursorStyle::Pointer
                }),
            label: label_text,
        }
    }
}

/// A composed view returned by [`Checkbox::with_label`].
pub struct CheckboxWithLabel {
    inner: crate::component::interactive::Clickable<HStack<(Checkbox, TextView)>>,
    label: String,
}

impl CheckboxWithLabel {
    /// Borrow the label text passed at construction (useful for tests).
    #[must_use]
    pub fn label_text(&self) -> &str {
        &self.label
    }
}

impl View for CheckboxWithLabel {
    type Element =
        <crate::component::interactive::Clickable<HStack<(Checkbox, TextView)>> as View>::Element;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        self.inner.build(ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.inner.rebuild(element, ctx)
    }
}

impl View for Checkbox {
    type Element = CheckboxElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let target = SubscriberTarget::for_element(id, ctx, crate::component::DirtyKind::Paint)
            .with_accessibility();
        let (_, checked_dependency) = DirectDependency::subscribe(&self.checked, target);
        let InteractionBindings {
            hovered: Some(hovered),
            pressed: Some(pressed),
            focused: Some(focused),
            focus_visible: Some(focus_visible),
            ..
        } = InteractionBindings::builder(ctx, id)
            .hovered()
            .pressed()
            .focused()
            .focus_visible()
            .build()
        else {
            unreachable!("requested slots are always populated by the builder")
        };
        let style = self.resolve_style(ctx);
        CheckboxElement {
            id,
            checked: self.checked.clone(),
            checked_dependency,
            style,
            disabled: self.disabled,
            on_toggle: self.on_toggle.clone(),
            accessibility_label: self.accessibility_label.clone(),
            hovered,
            pressed,
            focused,
            focus_visible,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Paint)
                .with_accessibility();
        let (_, dependency_update) = element
            .checked_dependency
            .prepare_read_or_replace(&self.checked, target);
        let resolved_style = self.resolve_style(ctx);
        let changed = element.style != resolved_style
            || element.disabled != self.disabled
            || element.accessibility_label != self.accessibility_label;
        element.style = resolved_style;
        element.disabled = self.disabled;
        element.checked = self.checked.clone();
        element.on_toggle = self.on_toggle.clone();
        element.accessibility_label = self.accessibility_label.clone();
        element.dirty.clear_rebuild();
        dependency_update.commit(&mut element.checked_dependency);
        changed
    }
}

/// Element backing for [`Checkbox`].
pub struct CheckboxElement {
    id: ElementId,
    checked: Binding<bool>,
    checked_dependency: DirectDependency,
    style: CheckboxStyle,
    disabled: bool,
    on_toggle: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    accessibility_label: Option<String>,
    hovered: Binding<bool>,
    pressed: Binding<bool>,
    focused: Binding<bool>,
    focus_visible: Binding<bool>,
    dirty: DirtyFlags,
}

impl CheckboxElement {
    /// Reflect the current checked state. Returns `false` if the binding
    /// has been unmounted.
    #[inline]
    #[must_use]
    pub fn is_checked(&self) -> bool {
        self.checked.try_get().unwrap_or(false)
    }

    #[inline]
    #[must_use]
    pub fn is_hovered(&self) -> bool {
        self.hovered.try_get().unwrap_or(false)
    }

    #[inline]
    #[must_use]
    pub fn is_pressed(&self) -> bool {
        self.pressed.try_get().unwrap_or(false)
    }

    #[inline]
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.focused.try_get().unwrap_or(false)
    }

    #[inline]
    #[must_use]
    pub fn is_focus_visible(&self) -> bool {
        self.focus_visible.try_get().unwrap_or(false)
    }

    fn toggle(&mut self) {
        let next = !self.is_checked();
        self.checked.set(next);
        if let Some(cb) = &self.on_toggle {
            cb(next);
        }
    }

    fn activate_from_keyboard(&mut self, event: &KeyboardEvent) -> EventOutcome {
        if !self.is_focused() || self.disabled {
            return EventOutcome::ignored();
        }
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
        // HTML parity: Space toggles, Enter does not (Enter is reserved
        // for form submit elsewhere on the page).
        if matches!(key, Key::Named(NamedKey::Space)) {
            self.toggle();
            return EventOutcome::handled();
        }
        EventOutcome::ignored()
    }

    fn activate(&mut self) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        self.toggle();
        EventOutcome::handled()
    }

    /// Apply the release half of a press session: clear pressed, then
    /// toggle the bound value when the cursor is still inside `bounds`
    /// and the checkbox is enabled.
    fn handle_press_release(&mut self, cursor: Point, bounds: Rect) {
        self.pressed.set(false);
        if self.disabled || !bounds.contains(cursor) {
            return;
        }
        self.toggle();
    }
}

/// Marker session handler for a checkbox press.
#[derive(Debug, Default)]
struct CheckboxPressHandler;

impl SessionHandler for CheckboxPressHandler {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {
        // Checkbox preserves visual `pressed` while the cursor drags
        // away; release decides whether to toggle.
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let cursor = ctx.cursor();
        if let Some((checkbox, bounds)) = ctx.holder_mut::<CheckboxElement>() {
            // Only an unclaimed pointer-up toggles. Every other terminal
            // reason transfers/cancels ownership and only clears press state.
            if matches!(reason, SessionEndReason::PointerUp) {
                checkbox.handle_press_release(cursor, bounds);
            } else {
                checkbox.pressed.set(false);
            }
        }
    }
}

impl Element for CheckboxElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.style.size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let bounds = Rect::new(Point::ZERO, size);
        let checked = self.is_checked();
        let hovered = self.is_hovered();
        let focus_visible = self.is_focus_visible();

        // Resolve per-state styling. Disabled wins; then checked-vs-not,
        // each subdividing by hover. Border picks up focus precedence.
        let bg = if self.disabled {
            self.style.background_disabled
        } else if checked && hovered {
            self.style.background_checked_hovered
        } else if checked {
            self.style.background_checked
        } else if hovered {
            self.style.background_hovered
        } else {
            self.style.background
        };
        let border = if self.disabled {
            self.style.border_disabled
        } else if focus_visible {
            self.style.border_focused
        } else if checked {
            self.style.border_checked
        } else if hovered {
            self.style.border_hovered
        } else {
            self.style.border
        };
        let mut shadows = self.style.shadows.clone();
        if focus_visible && !self.disabled {
            shadows.extend(self.style.shadow_focused.iter().copied());
        }

        ctx.draw_rect(
            bounds,
            &BoxStyle::new()
                .fill(bg)
                .stroke(border)
                .corner_radii(CornerRadii::all(self.style.corner_radius))
                .shadows(shadows),
        );

        if checked {
            // Checkmark V scaled to the box. Coordinates assume 14x14 and
            // scale uniformly so the same glyph reads at any size.
            let sx = size.width / 14.0;
            let sy = size.height / 14.0;
            let stroke = Stroke::new(self.style.check_color, self.style.check_stroke_width);
            let p1 = Point::new(3.5 * sx, 7.5 * sy);
            let p2 = Point::new(6.0 * sx, 10.0 * sy);
            let p3 = Point::new(10.5 * sx, 4.5 * sy);
            ctx.draw_line(p1, p2, stroke);
            ctx.draw_line(p2, p3, stroke);
        }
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
            CursorStyle::NotAllowed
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

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Lifecycle for CheckboxElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.checked_dependency.detach();
    }
}

impl Focusable for CheckboxElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl CommandProvider for CheckboxElement {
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

impl Accessible for CheckboxElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::CheckBox)
            .element_id(self.id)
            .state(AccessibilityState {
                focused: self.is_focused(),
                selected: self.is_checked(),
                toggled: Some(self.is_checked()),
                expanded: None,
                multiselectable: false,
                disabled: self.disabled,
            });
        if !self.disabled {
            node = node
                .action(AccessibilityAction::Focus)
                .action(AccessibilityAction::Press);
        }
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        Some(node)
    }

    fn is_semantic_boundary(&self) -> bool {
        true
    }
}

impl EventHandler for CheckboxElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseLeft { .. } => {
                self.hovered.set(false);
                self.pressed.set(false);
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                self.focus_visible.set(false);
                EventOutcome::handled()
            }
            _ if self.disabled => EventOutcome::ignored(),
            InputEvent::PointerEntered { .. } => {
                self.hovered.set(true);
                EventOutcome::handled()
            }
            InputEvent::FocusGained { visible, .. } => {
                self.focused.set(true);
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::FocusVisibilityChanged { visible, .. } => {
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::Keyboard { event, .. } => self.activate_from_keyboard(event),
            InputEvent::MouseMoved { x, y, .. } => {
                let now_hovered = bounds.contains(Point::new(*x, *y));
                self.hovered.set(now_hovered);
                EventOutcome::ignored()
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
                let point = Point::new(*x, *y);
                if !bounds.contains(point) {
                    return EventOutcome::ignored();
                }
                self.pressed.set(true);
                if !ctx.request_session(PointerSession::cooperative(
                    PointerId::mouse_button(MouseButton::Left),
                    self.id,
                    point,
                    Box::new(CheckboxPressHandler),
                )) {
                    self.pressed.set(false);
                    return EventOutcome::ignored();
                }
                EventOutcome::capture_current(ctx)
            }
            _ => EventOutcome::ignored(),
        }
    }
}
#[cfg(test)]
mod tests;
