//! Switch / toggle composite component.
//!
//! A focusable, keyboard-accessible two-state control for boolean settings.
//! It follows the same interaction model as a desktop checkbox: click/tap
//! inside bounds toggles, Space toggles while focused, Enter is left for form
//! submit behavior.
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::Switch;
//!
//! Switch::new(enabled)
//!     .on_toggle(|is_on| println!("enabled = {is_on}"))
//!     .with_label("Enable live updates")
//! ```

use crate::component::ElementNode;
use std::sync::Arc;

use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
};
use crate::component::context::LayoutCtx;
use crate::component::interactive::InteractionBindings;
use crate::component::primitives::TextView;
use crate::component::{
    Accessible, BuildContext, CommandContext, CommandProvider, DirtyFlags, Element, EventContext,
    EventHandler, EventOutcome, Focusable, HStack, InputEvent, InteractionModifiers, Lifecycle,
    View,
};
use crate::environment::KuiControlTheme;
use crate::gesture::PointerId;
use crate::input::{Command, CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{
    ElementId, FocusBehavior, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
};
use crate::layout::{BoxConstraints, CornerRadii, Flexibility, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::render::{BoxStyle, RenderContext};
use crate::state::Binding;
use crate::style::{Color, Shadow, Stroke};

/// Per-state styling for [`Switch`].
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchStyle {
    /// Track dimensions.
    pub size: Size,
    /// Thumb inset from the track edge.
    pub thumb_inset: f32,
    /// Track background when off.
    pub track_background: Color,
    /// Track background when off and hovered.
    pub track_background_hovered: Color,
    /// Track background when on.
    pub track_background_on: Color,
    /// Track background when on and hovered.
    pub track_background_on_hovered: Color,
    /// Track background when disabled.
    pub track_background_disabled: Color,
    /// Track border when off.
    pub track_border: Stroke,
    /// Track border when off and hovered.
    pub track_border_hovered: Stroke,
    /// Track border when on.
    pub track_border_on: Stroke,
    /// Track border when disabled.
    pub track_border_disabled: Stroke,
    /// Thumb color when off.
    pub thumb_color: Color,
    /// Thumb color when on.
    pub thumb_color_on: Color,
    /// Thumb color when disabled.
    pub thumb_color_disabled: Color,
    /// Thumb border when enabled.
    pub thumb_border: Stroke,
    /// Thumb border when disabled.
    pub thumb_border_disabled: Stroke,
    /// Idle thumb shadow stack.
    pub thumb_shadows: Vec<Shadow>,
    /// Focus ring shadow stack.
    pub focus_shadows: Vec<Shadow>,
}

impl Default for SwitchStyle {
    fn default() -> Self {
        Self {
            size: Size::new(44.0, 24.0),
            thumb_inset: 3.0,
            track_background: Color::rgb(0x31, 0x32, 0x44),
            track_background_hovered: Color::rgb(0x45, 0x47, 0x5a),
            track_background_on: Color::rgb(0x89, 0xb4, 0xfa),
            track_background_on_hovered: Color::rgb(0x9a, 0xc1, 0xff),
            track_background_disabled: Color::rgb(0x18, 0x18, 0x25),
            track_border: Stroke::new(Color::rgb(0x6c, 0x70, 0x86), 1.0),
            track_border_hovered: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            track_border_on: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            track_border_disabled: Stroke::new(Color::rgb(0x45, 0x47, 0x5a), 1.0),
            thumb_color: Color::rgb(0xcd, 0xd6, 0xf4),
            thumb_color_on: Color::rgb(0x1e, 0x1e, 0x2e),
            thumb_color_disabled: Color::rgb(0x6c, 0x70, 0x86),
            thumb_border: Stroke::new(Color::rgba(0x11, 0x11, 0x1b, 0x66), 1.0),
            thumb_border_disabled: Stroke::new(Color::rgb(0x45, 0x47, 0x5a), 1.0),
            thumb_shadows: vec![Shadow::drop(
                0.0,
                1.0,
                0.0,
                Color::rgba(0x11, 0x11, 0x1b, 0x4d),
            )],
            focus_shadows: vec![Shadow::ring(2.0, Color::rgba(0x89, 0xb4, 0xfa, 0x4d))],
        }
    }
}

impl SwitchStyle {
    /// Create a default switch style.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// A switch view bound to `Binding<bool>`.
pub struct Switch {
    is_on: Binding<bool>,
    style: SwitchStyle,
    disabled: bool,
    on_toggle: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    accessibility_label: Option<String>,
}

impl Switch {
    /// Create a switch bound to `is_on`.
    pub fn new(is_on: Binding<bool>) -> Self {
        Self {
            is_on,
            style: SwitchStyle::default(),
            disabled: false,
            on_toggle: None,
            accessibility_label: None,
        }
    }

    /// Apply a custom style.
    ///
    /// Fields the caller leaves at `SwitchStyle::default()` baseline
    /// inherit from the active `KuiControlTheme`. Only fields the caller
    /// explicitly changes from baseline win over the theme.
    #[must_use]
    pub fn style(mut self, style: SwitchStyle) -> Self {
        self.style = style;
        self
    }

    /// Disable the switch.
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

    /// Set an accessibility label for the switch.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Compose the switch with a text label and extend the click target to
    /// include that label.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> SwitchWithLabel {
        let text = label.into();
        if self.accessibility_label.is_none() {
            self.accessibility_label = Some(text.clone());
        }
        let label_color = Color::rgb(0xa6, 0xad, 0xc8);
        let font_size = 13.0;
        let label_view = TextView::new(text.clone())
            .font_size(font_size)
            .color(label_color);
        let is_on = self.is_on.clone();
        let on_toggle = self.on_toggle.clone();
        let disabled = self.disabled;
        SwitchWithLabel {
            inner: HStack::new((self, label_view))
                .spacing(8.0)
                .on_tap(move || {
                    if disabled {
                        return;
                    }
                    let next = !is_on.try_get().unwrap_or(false);
                    is_on.set(next);
                    if let Some(cb) = &on_toggle {
                        cb(next);
                    }
                })
                .cursor_style(if disabled {
                    CursorStyle::NotAllowed
                } else {
                    CursorStyle::Pointer
                }),
            label: text,
        }
    }

    fn resolve_style(
        &self,
        control_theme: Option<&Arc<dyn KuiControlTheme>>,
        style_context: &crate::responsive::StyleContext,
    ) -> SwitchStyle {
        let mut resolved = control_theme.map_or_else(SwitchStyle::default, |theme| {
            theme.switch_with_context(style_context)
        });

        let baseline = SwitchStyle::default();
        if self.style.size != baseline.size {
            resolved.size = self.style.size;
        }
        if self.style.thumb_inset != baseline.thumb_inset {
            resolved.thumb_inset = self.style.thumb_inset;
        }
        if self.style.track_background != baseline.track_background {
            resolved.track_background = self.style.track_background;
        }
        if self.style.track_background_hovered != baseline.track_background_hovered {
            resolved.track_background_hovered = self.style.track_background_hovered;
        }
        if self.style.track_background_on != baseline.track_background_on {
            resolved.track_background_on = self.style.track_background_on;
        }
        if self.style.track_background_on_hovered != baseline.track_background_on_hovered {
            resolved.track_background_on_hovered = self.style.track_background_on_hovered;
        }
        if self.style.track_background_disabled != baseline.track_background_disabled {
            resolved.track_background_disabled = self.style.track_background_disabled;
        }
        if self.style.track_border != baseline.track_border {
            resolved.track_border = self.style.track_border;
        }
        if self.style.track_border_hovered != baseline.track_border_hovered {
            resolved.track_border_hovered = self.style.track_border_hovered;
        }
        if self.style.track_border_on != baseline.track_border_on {
            resolved.track_border_on = self.style.track_border_on;
        }
        if self.style.track_border_disabled != baseline.track_border_disabled {
            resolved.track_border_disabled = self.style.track_border_disabled;
        }
        if self.style.thumb_color != baseline.thumb_color {
            resolved.thumb_color = self.style.thumb_color;
        }
        if self.style.thumb_color_on != baseline.thumb_color_on {
            resolved.thumb_color_on = self.style.thumb_color_on;
        }
        if self.style.thumb_color_disabled != baseline.thumb_color_disabled {
            resolved.thumb_color_disabled = self.style.thumb_color_disabled;
        }
        if self.style.thumb_border != baseline.thumb_border {
            resolved.thumb_border = self.style.thumb_border;
        }
        if self.style.thumb_border_disabled != baseline.thumb_border_disabled {
            resolved.thumb_border_disabled = self.style.thumb_border_disabled;
        }
        if self.style.thumb_shadows != baseline.thumb_shadows {
            resolved.thumb_shadows = self.style.thumb_shadows.clone();
        }
        if self.style.focus_shadows != baseline.focus_shadows {
            resolved.focus_shadows = self.style.focus_shadows.clone();
        }
        resolved
    }
}

/// Alias for APIs that call this control a toggle.
pub type Toggle = Switch;

/// Alias for [`SwitchElement`].
pub type ToggleElement = SwitchElement;

/// Alias for [`SwitchStyle`].
pub type ToggleStyle = SwitchStyle;

/// A composed view returned by [`Switch::with_label`].
pub struct SwitchWithLabel {
    inner: crate::component::interactive::Clickable<HStack<(Switch, TextView)>>,
    label: String,
}

impl SwitchWithLabel {
    /// Borrow the label text passed at construction.
    #[must_use]
    pub fn label_text(&self) -> &str {
        &self.label
    }
}

impl View for SwitchWithLabel {
    type Element =
        <crate::component::interactive::Clickable<HStack<(Switch, TextView)>> as View>::Element;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        self.inner.build(ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.inner.rebuild(element, ctx)
    }
}

impl View for Switch {
    type Element = SwitchElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let target = SubscriberTarget::for_element(id, ctx, crate::component::DirtyKind::Paint)
            .with_accessibility();
        let (_, value_dependency) = DirectDependency::subscribe(&self.is_on, target);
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
        SwitchElement {
            id,
            is_on: self.is_on.clone(),
            value_dependency,
            style: self.resolve_style(ctx.control_theme(), &ctx.style_context()),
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
            .value_dependency
            .prepare_read_or_replace(&self.is_on, target);
        let style = self.resolve_style(ctx.control_theme(), &ctx.style_context());
        let changed = element.style != style
            || element.disabled != self.disabled
            || element.accessibility_label != self.accessibility_label;
        element.style = style;
        element.disabled = self.disabled;
        element.is_on = self.is_on.clone();
        element.on_toggle = self.on_toggle.clone();
        element.accessibility_label = self.accessibility_label.clone();
        element.dirty.clear_rebuild();
        dependency_update.commit(&mut element.value_dependency);
        changed
    }
}

/// Element backing for [`Switch`].
pub struct SwitchElement {
    id: ElementId,
    is_on: Binding<bool>,
    value_dependency: DirectDependency,
    style: SwitchStyle,
    disabled: bool,
    on_toggle: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    accessibility_label: Option<String>,
    hovered: Binding<bool>,
    pressed: Binding<bool>,
    focused: Binding<bool>,
    focus_visible: Binding<bool>,
    dirty: DirtyFlags,
}

impl SwitchElement {
    /// Reflect the current on/off state. Returns `false` if the binding has
    /// been unmounted.
    #[inline]
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.is_on.try_get().unwrap_or(false)
    }

    /// Check if the switch is currently hovered.
    #[inline]
    #[must_use]
    pub fn is_hovered(&self) -> bool {
        self.hovered.try_get().unwrap_or(false)
    }

    /// Check if the switch is currently pressed.
    #[inline]
    #[must_use]
    pub fn is_pressed(&self) -> bool {
        self.pressed.try_get().unwrap_or(false)
    }

    /// Check if the switch is currently focused.
    #[inline]
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.focused.try_get().unwrap_or(false)
    }

    /// Check if the switch should draw visible focus chrome.
    #[inline]
    #[must_use]
    pub fn is_focus_visible(&self) -> bool {
        self.focus_visible.try_get().unwrap_or(false)
    }

    fn toggle(&mut self) {
        let next = !self.is_on();
        self.is_on.set(next);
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
    /// toggle the bound value when the cursor is still inside `bounds`.
    fn handle_press_release(&mut self, cursor: Point, bounds: Rect) {
        self.pressed.set(false);
        if self.disabled || !bounds.contains(cursor) {
            return;
        }
        self.toggle();
    }

    fn track_background(&self, is_on: bool, hovered: bool) -> Color {
        if self.disabled {
            self.style.track_background_disabled
        } else if is_on && hovered {
            self.style.track_background_on_hovered
        } else if is_on {
            self.style.track_background_on
        } else if hovered {
            self.style.track_background_hovered
        } else {
            self.style.track_background
        }
    }

    fn track_border(&self, is_on: bool, hovered: bool) -> Stroke {
        if self.disabled {
            self.style.track_border_disabled
        } else if is_on {
            self.style.track_border_on
        } else if hovered {
            self.style.track_border_hovered
        } else {
            self.style.track_border
        }
    }

    fn thumb_color(&self, is_on: bool) -> Color {
        if self.disabled {
            self.style.thumb_color_disabled
        } else if is_on {
            self.style.thumb_color_on
        } else {
            self.style.thumb_color
        }
    }

    fn thumb_border(&self) -> Stroke {
        if self.disabled {
            self.style.thumb_border_disabled
        } else {
            self.style.thumb_border
        }
    }

    fn thumb_bounds(&self, size: Size, is_on: bool) -> Rect {
        let inset = self.style.thumb_inset.max(0.0);
        let diameter = (size.height - inset * 2.0).max(0.0).min(size.width);
        let travel = (size.width - inset * 2.0 - diameter).max(0.0);
        let x = inset + if is_on { travel } else { 0.0 };
        let y = (size.height - diameter) * 0.5;
        Rect::from_xywh(x, y, diameter, diameter)
    }
}

impl Element for SwitchElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.style.size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let bounds = Rect::new(Point::ZERO, size);
        let is_on = self.is_on();
        let hovered = self.is_hovered();
        let focus_visible = self.is_focus_visible();
        let radius = size.height * 0.5;
        let mut shadows = Vec::new();
        if focus_visible && !self.disabled {
            shadows.extend(self.style.focus_shadows.iter().copied());
        }

        ctx.draw_rect(
            bounds,
            &BoxStyle::new()
                .fill(self.track_background(is_on, hovered))
                .stroke(self.track_border(is_on, hovered))
                .corner_radii(CornerRadii::all(radius))
                .shadows(shadows),
        );

        let thumb_bounds = self.thumb_bounds(size, is_on);
        let thumb_radii = CornerRadii::all(thumb_bounds.height() * 0.5);
        for shadow in &self.style.thumb_shadows {
            ctx.draw_shadow(thumb_bounds, thumb_radii, *shadow);
        }
        ctx.draw_rect(
            thumb_bounds,
            &BoxStyle::new()
                .fill(self.thumb_color(is_on))
                .stroke(self.thumb_border())
                .corner_radii(thumb_radii),
        );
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

impl Lifecycle for SwitchElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.value_dependency.detach();
    }
}

impl Focusable for SwitchElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl CommandProvider for SwitchElement {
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

impl Accessible for SwitchElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let is_on = self.is_on();
        let mut node = AccessibilityNode::new(AccessibilityRole::Switch)
            .element_id(self.id)
            .value(if is_on { "on" } else { "off" })
            .state(AccessibilityState {
                focused: self.is_focused(),
                selected: false,
                toggled: Some(is_on),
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

/// Marker session handler for a switch press.
#[derive(Debug, Default)]
struct SwitchPressHandler;

impl SessionHandler for SwitchPressHandler {
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let cursor = ctx.cursor();
        if let Some((switch, bounds)) = ctx.holder_mut::<SwitchElement>() {
            // Only an unclaimed pointer-up toggles. Every other terminal
            // reason transfers/cancels ownership and only clears press state.
            if matches!(reason, SessionEndReason::PointerUp) {
                switch.handle_press_release(cursor, bounds);
            } else {
                switch.pressed.set(false);
            }
        }
    }
}

impl EventHandler for SwitchElement {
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
                    Box::new(SwitchPressHandler),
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
