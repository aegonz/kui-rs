//! [`StepperElement`]: element backing [`Stepper`]. Renders paired ± buttons
//! and routes pointer + keyboard input to `increment` / `decrement`.
//!
//! [`Stepper`]: super::Stepper

use crate::accessibility::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityNode, AccessibilityRole,
    AccessibilityState,
};
use crate::component::{
    Accessible, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, Focusable, InputEvent, LayoutCtx, Lifecycle,
};
use crate::input::{CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{BoxConstraints, CornerRadii, Flexibility, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::render::{BoxStyle, RenderContext};
use crate::state::Binding;
use crate::style::Stroke;

use super::helpers::{OnChangeFn, create_stepper_bindings, format_value};
use super::range::SliderRange;
use super::style::StepperStyle;

/// Element backing [`Stepper`].
///
/// [`Stepper`]: super::Stepper
pub struct StepperElement {
    id: ElementId,
    value: Binding<f32>,
    value_dependency: DirectDependency,
    pub(super) range: SliderRange,
    style: StepperStyle,
    disabled: bool,
    on_change: Option<OnChangeFn>,
    accessibility_label: Option<String>,
    hovered_minus: Binding<bool>,
    hovered_plus: Binding<bool>,
    focused: Binding<bool>,
    focus_visible: Binding<bool>,
    dirty: DirtyFlags,
}

pub(super) struct StepperConfig {
    pub(super) value: Binding<f32>,
    pub(super) range: SliderRange,
    pub(super) style: StepperStyle,
    pub(super) disabled: bool,
    pub(super) on_change: Option<OnChangeFn>,
    pub(super) accessibility_label: Option<String>,
}

impl StepperElement {
    /// Construct a [`StepperElement`] and its interaction bindings.
    ///
    /// [`Stepper`]: super::Stepper
    pub(super) fn build(config: StepperConfig, ctx: &BuildContext<'_>) -> Self {
        let StepperConfig {
            value,
            range,
            style,
            disabled,
            on_change,
            accessibility_label,
        } = config;
        let id = ElementId::new();
        let (hovered_minus, hovered_plus, focused, focus_visible) =
            create_stepper_bindings(ctx, id);
        let target = SubscriberTarget::for_element(id, ctx, crate::component::DirtyKind::Paint)
            .with_accessibility();
        let (_, value_dependency) = DirectDependency::subscribe(&value, target);
        Self {
            id,
            value,
            value_dependency,
            range,
            style,
            disabled,
            on_change,
            accessibility_label,
            hovered_minus,
            hovered_plus,
            focused,
            focus_visible,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    pub(super) fn update(
        &mut self,
        config: StepperConfig,
        ctx: &crate::component::BuildContext<'_>,
    ) -> bool {
        let StepperConfig {
            value,
            range,
            style,
            disabled,
            on_change,
            accessibility_label,
        } = config;
        let target =
            SubscriberTarget::for_element(self.id, ctx, crate::component::DirtyKind::Paint)
                .with_accessibility();
        let (_, dependency_update) = self
            .value_dependency
            .prepare_read_or_replace(&value, target);
        let changed = self.range != range
            || self.style != style
            || self.disabled != disabled
            || self.accessibility_label != accessibility_label;
        self.value = value;
        self.range = range;
        self.style = style;
        self.disabled = disabled;
        self.on_change = on_change;
        self.accessibility_label = accessibility_label;
        self.dirty.clear_rebuild();
        dependency_update.commit(&mut self.value_dependency);
        changed
    }

    /// Current value, clamped to range.
    #[inline]
    #[must_use]
    pub fn value(&self) -> f32 {
        self.range
            .clamp(self.value.try_get().unwrap_or(self.range.min))
    }

    fn write_value(&mut self, raw: f32) {
        let next = self.range.quantize(raw);
        let prev = self.value();
        if (next - prev).abs() < f32::EPSILON {
            return;
        }
        self.value.set(next);
        if let Some(cb) = &self.on_change {
            cb(next);
        }
    }

    fn step_delta(&self) -> f32 {
        self.range.step.unwrap_or(1.0)
    }

    /// Increment by step, clamped to `max`.
    pub fn increment(&mut self) {
        let delta = self.step_delta();
        self.write_value(self.value() + delta);
    }

    /// Decrement by step, clamped to `min`.
    pub fn decrement(&mut self) {
        let delta = self.step_delta();
        self.write_value(self.value() - delta);
    }

    fn minus_bounds(&self, _size: Size) -> Rect {
        Rect::from_xywh(0.0, 0.0, self.style.button_size, self.style.button_size)
    }

    fn plus_bounds(&self, size: Size) -> Rect {
        Rect::from_xywh(
            size.width - self.style.button_size,
            0.0,
            self.style.button_size,
            self.style.button_size,
        )
    }

    fn handle_keyboard(&mut self, event: &KeyboardEvent) -> EventOutcome {
        if !self.is_focused() || self.disabled {
            return EventOutcome::ignored();
        }
        let KeyboardEvent::Pressed { key, modifiers, .. } = event else {
            return EventOutcome::ignored();
        };
        if !modifiers.is_empty() {
            return EventOutcome::ignored();
        }
        match key {
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowLeft) => {
                self.decrement();
                EventOutcome::handled()
            }
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowRight) => {
                self.increment();
                EventOutcome::handled()
            }
            _ => EventOutcome::ignored(),
        }
    }

    /// Focus state — kept on the element for tests and theming.
    #[inline]
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.focused.try_get().unwrap_or(false)
    }
}

impl Element for StepperElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let min_width =
            self.style.button_size * 2.0 + self.style.label_min_width + self.style.spacing * 2.0;
        let height = self.style.button_size;
        // `proposal.width.to_finite(min_width)` → bounded axis takes its max,
        // otherwise the natural `min_width`; then floored at `min_width`.
        let available = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            min_width
        };
        let width = available.max(min_width);
        constraints.constrain(Size::new(width, height))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Minus button.
        let minus = self.minus_bounds(size);
        let minus_bg = if self.disabled {
            self.style.button_background_disabled
        } else if self.hovered_minus.try_get().unwrap_or(false) {
            self.style.button_background_hovered
        } else {
            self.style.button_background
        };
        let border = if self.disabled {
            self.style.border_disabled
        } else {
            self.style.border
        };
        ctx.draw_rect(
            minus,
            &BoxStyle::new()
                .fill(minus_bg)
                .stroke(border)
                .corner_radii(CornerRadii::all(self.style.corner_radius)),
        );
        // Minus glyph.
        let stroke = Stroke::new(self.style.glyph_color, self.style.glyph_stroke_width);
        let cy = minus.origin.y + minus.size.height * 0.5;
        let pad = minus.size.width * 0.3;
        ctx.draw_line(
            Point::new(minus.origin.x + pad, cy),
            Point::new(minus.origin.x + minus.size.width - pad, cy),
            stroke,
        );

        // Plus button.
        let plus = self.plus_bounds(size);
        let plus_bg = if self.disabled {
            self.style.button_background_disabled
        } else if self.hovered_plus.try_get().unwrap_or(false) {
            self.style.button_background_hovered
        } else {
            self.style.button_background
        };
        ctx.draw_rect(
            plus,
            &BoxStyle::new()
                .fill(plus_bg)
                .stroke(border)
                .corner_radii(CornerRadii::all(self.style.corner_radius)),
        );
        let cx = plus.origin.x + plus.size.width * 0.5;
        let cy = plus.origin.y + plus.size.height * 0.5;
        let pad = plus.size.width * 0.3;
        ctx.draw_line(
            Point::new(plus.origin.x + pad, cy),
            Point::new(plus.origin.x + plus.size.width - pad, cy),
            stroke,
        );
        ctx.draw_line(
            Point::new(cx, plus.origin.y + pad),
            Point::new(cx, plus.origin.y + plus.size.height - pad),
            stroke,
        );

        // Label is drawn by callers as text overlays — the composite renders
        // only its chrome here. Callers embed Stepper inside an HStack whose
        // middle child is a TextView reading the value.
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

impl Lifecycle for StepperElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.value_dependency.detach();
    }
}

impl Focusable for StepperElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl Accessible for StepperElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::Slider)
            .element_id(self.id)
            .value(format_value(self.value()))
            .payload(crate::accessibility::RolePayload::Slider {
                value: self.value(),
                min: self.range.min,
                max: self.range.max,
                step: self.range.step,
            })
            .state(AccessibilityState {
                focused: self.is_focused(),
                disabled: self.disabled,
                ..AccessibilityState::default()
            });
        if !self.disabled {
            // Increment/Decrement replaces the previously-advertised Press,
            // which was verified dead: no CommandProvider consumed the
            // synthesized activate, and Enter is ignored by the keyboard
            // handler — an advertise-without-handle contract violation
            // (audit C-030).
            node = node
                .action(AccessibilityAction::Focus)
                .action(AccessibilityAction::Increment)
                .action(AccessibilityAction::Decrement)
                .action(AccessibilityAction::SetValue);
        }
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        Some(node)
    }

    fn is_semantic_boundary(&self) -> bool {
        true
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        // `increment`/`decrement` are the exact handlers the ± buttons and
        // arrow keys invoke; numeric SetValue funnels through the same
        // `write_value` quantize/clamp/on_change path (audit C-030).
        match request {
            AccessibilityActionRequest::Increment => {
                self.increment();
                EventOutcome::accessibility()
            }
            AccessibilityActionRequest::Decrement => {
                self.decrement();
                EventOutcome::accessibility()
            }
            #[allow(clippy::cast_possible_truncation)]
            AccessibilityActionRequest::SetNumericValue(value) => {
                self.write_value(*value as f32);
                EventOutcome::accessibility()
            }
            _ => EventOutcome::ignored(),
        }
    }
}

impl EventHandler for StepperElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                self.focus_visible.set(false);
                EventOutcome::handled()
            }
            _ if self.disabled => EventOutcome::ignored(),
            InputEvent::FocusGained { visible, .. } => {
                self.focused.set(true);
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::FocusVisibilityChanged { visible, .. } => {
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::Keyboard { event, .. } => self.handle_keyboard(event),
            InputEvent::MouseLeft { .. } => {
                self.hovered_minus.set(false);
                self.hovered_plus.set(false);
                EventOutcome::handled()
            }
            InputEvent::MouseMoved { x, y, .. } => {
                let local = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                self.hovered_minus
                    .set(self.minus_bounds(bounds.size).contains(local));
                self.hovered_plus
                    .set(self.plus_bounds(bounds.size).contains(local));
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
                let local = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                if self.minus_bounds(bounds.size).contains(local) {
                    self.decrement();
                    EventOutcome::handled()
                } else if self.plus_bounds(bounds.size).contains(local) {
                    self.increment();
                    EventOutcome::handled()
                } else {
                    EventOutcome::ignored()
                }
            }
            _ => EventOutcome::ignored(),
        }
    }
}
