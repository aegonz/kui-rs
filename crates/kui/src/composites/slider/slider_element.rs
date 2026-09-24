//! [`SliderElement`]: the element backing both [`Slider`] and
//! [`VerticalSlider`]. Holds value/range/style state, dispatches keyboard
//! and pointer input, drives the [`SliderDragHandler`] session, and renders
//! the track + thumb + focus ring.
//!
//! [`Slider`]: super::Slider
//! [`VerticalSlider`]: super::VerticalSlider

use crate::accessibility::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityNode, AccessibilityRole,
    AccessibilityState,
};
use crate::component::interactive::InteractionBindings;
use crate::component::{
    Accessible, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, Focusable, InputEvent, LayoutCtx, Lifecycle,
};
use crate::gesture::PointerId;
use crate::input::{CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{
    ElementId, FocusBehavior, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
};
use crate::layout::{BoxConstraints, CornerRadii, Flexibility, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::render::{BoxStyle, RenderContext};
use crate::state::Binding;

use super::helpers::{OnChangeFn, format_value};
use super::range::SliderRange;
use super::slider_builder::SliderOrientation;
use super::style::SliderStyle;

/// Marker session handler for a slider thumb drag.
///
/// The drag state of interest (orientation, range, thumb diameter, value
/// binding) all live on [`SliderElement`]; this handler is a marker that
/// resolves the live element each event and delegates the math via
/// [`SliderElement::apply_drag_at`]. The session itself outlives any
/// element rebuild — if the holder vanishes mid-drag, `holder_mut`
/// returns `None` and the move is a no-op until POINTER_UP ends the
/// session.
#[derive(Debug, Default)]
pub(crate) struct SliderDragHandler;

impl SessionHandler for SliderDragHandler {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let cursor = ctx.cursor();
        if let Some((slider, bounds)) = ctx.holder_mut::<SliderElement>() {
            slider.apply_drag_at(cursor, bounds);
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        if let Some((slider, _)) = ctx.holder_mut::<SliderElement>() {
            slider.dragging.set(false);
        }
    }
}

/// Element backing both [`Slider`] and [`VerticalSlider`].
///
/// [`Slider`]: super::Slider
/// [`VerticalSlider`]: super::VerticalSlider
pub struct SliderElement {
    id: ElementId,
    value: Binding<f32>,
    value_dependency: DirectDependency,
    range: SliderRange,
    style: SliderStyle,
    disabled: bool,
    on_change: Option<OnChangeFn>,
    accessibility_label: Option<String>,
    orientation: SliderOrientation,
    pub(super) dragging: Binding<bool>,
    focused: Binding<bool>,
    focus_visible: Binding<bool>,
    dirty: DirtyFlags,
}

pub(super) struct SliderConfig {
    pub(super) value: Binding<f32>,
    pub(super) range: SliderRange,
    pub(super) style: SliderStyle,
    pub(super) disabled: bool,
    pub(super) on_change: Option<OnChangeFn>,
    pub(super) accessibility_label: Option<String>,
    pub(super) orientation: SliderOrientation,
}

impl SliderElement {
    pub(super) fn build(config: SliderConfig, ctx: &BuildContext) -> Self {
        let SliderConfig {
            value,
            range,
            style,
            disabled,
            on_change,
            accessibility_label,
            orientation,
        } = config;
        let id = ElementId::new();
        let InteractionBindings {
            dragging: Some(dragging),
            focused: Some(focused),
            focus_visible: Some(focus_visible),
            ..
        } = InteractionBindings::builder(ctx, id)
            .dragging()
            .focused()
            .focus_visible()
            .build()
        else {
            unreachable!("requested slots are always populated by the builder")
        };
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
            orientation,
            dragging,
            focused,
            focus_visible,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    pub(super) fn update(&mut self, config: SliderConfig, ctx: &BuildContext<'_>) -> bool {
        let SliderConfig {
            value,
            range,
            style,
            disabled,
            on_change,
            accessibility_label,
            orientation,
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
            || self.accessibility_label != accessibility_label
            || self.orientation != orientation;
        self.value = value;
        self.range = range;
        self.style = style;
        self.disabled = disabled;
        self.on_change = on_change;
        self.accessibility_label = accessibility_label;
        self.orientation = orientation;
        self.dirty.clear_rebuild();
        dependency_update.commit(&mut self.value_dependency);
        changed
    }

    /// Current value, clamped to the range.
    #[inline]
    #[must_use]
    pub fn value(&self) -> f32 {
        self.range
            .clamp(self.value.try_get().unwrap_or(self.range.min))
    }

    /// True while the user is dragging the thumb.
    #[inline]
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.dragging.try_get().unwrap_or(false)
    }

    /// True when the slider is focused.
    #[inline]
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.focused.try_get().unwrap_or(false)
    }

    /// True when focus is visible (i.e. last focus came from keyboard).
    #[inline]
    #[must_use]
    pub fn is_focus_visible(&self) -> bool {
        self.focus_visible.try_get().unwrap_or(false)
    }

    /// Range carried by this slider.
    #[inline]
    #[must_use]
    pub fn range(&self) -> SliderRange {
        self.range
    }

    /// Orientation (horizontal vs. vertical).
    #[inline]
    #[must_use]
    pub fn orientation(&self) -> SliderOrientation {
        self.orientation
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

    /// Convert local pointer coordinates into a slider value, accounting for
    /// orientation, track padding, and the thumb's half-width / half-height.
    fn value_from_local(&self, local: Point, size: Size) -> f32 {
        let extent = self.range.extent();
        if extent <= 0.0 {
            return self.range.min;
        }
        let half = self.style.thumb_diameter * 0.5;
        let frac = match self.orientation {
            SliderOrientation::Horizontal => {
                let usable = (size.width - 2.0 * half).max(f32::EPSILON);
                ((local.x - half) / usable).clamp(0.0, 1.0)
            }
            SliderOrientation::Vertical => {
                let usable = (size.height - 2.0 * half).max(f32::EPSILON);
                // y grows downward; vertical slider top = max value.
                1.0 - ((local.y - half) / usable).clamp(0.0, 1.0)
            }
        };
        self.range.min + frac * extent
    }

    /// Apply a drag move: cursor in window coords + the slider's absolute
    /// bounds → quantize + write the new value. Called from
    /// [`SliderDragHandler::on_move`] while a session is active.
    fn apply_drag_at(&mut self, cursor: Point, bounds: Rect) {
        let local = Point::new(cursor.x - bounds.origin.x, cursor.y - bounds.origin.y);
        let raw = self.value_from_local(local, bounds.size);
        self.write_value(raw);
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
        let step = self.range.keyboard_step();
        let page = self.range.page_step();
        let current = self.value();
        let new_value = match key {
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowDown) => current - step,
            Key::Named(NamedKey::ArrowRight | NamedKey::ArrowUp) => current + step,
            Key::Named(NamedKey::PageDown) => current - page,
            Key::Named(NamedKey::PageUp) => current + page,
            Key::Named(NamedKey::Home) => self.range.min,
            Key::Named(NamedKey::End) => self.range.max,
            _ => return EventOutcome::ignored(),
        };
        self.write_value(new_value);
        EventOutcome::handled()
    }

    fn draw_thumb(&self, ctx: &mut RenderContext, center: Point) {
        let radius = self.style.thumb_diameter * 0.5;
        let bounds = Rect::from_xywh(
            center.x - radius,
            center.y - radius,
            self.style.thumb_diameter,
            self.style.thumb_diameter,
        );
        let fill = if self.disabled {
            self.style.thumb_color_disabled
        } else {
            self.style.thumb_color
        };
        let mut shadows = self.style.thumb_shadows.clone();
        if self.is_focus_visible() && !self.disabled {
            shadows.extend(self.style.focus_ring.iter().copied());
        }
        ctx.draw_rect(
            bounds,
            &BoxStyle::new()
                .fill(fill)
                .stroke(self.style.thumb_border)
                .corner_radii(CornerRadii::all(radius))
                .shadows(shadows),
        );
    }
}

impl Element for SliderElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let cross = self
            .style
            .thumb_diameter
            .max(self.style.track_thickness + 2.0);
        // `proposal.{width,height}.to_finite(160.0)` → bounded main axis takes
        // its max, otherwise the 160pt default; the cross axis is fixed.
        let size = match self.orientation {
            SliderOrientation::Horizontal => {
                let width = if constraints.has_bounded_width() {
                    constraints.max.width
                } else {
                    160.0
                };
                Size::new(width, cross)
            }
            SliderOrientation::Vertical => {
                let height = if constraints.has_bounded_height() {
                    constraints.max.height
                } else {
                    160.0
                };
                Size::new(cross, height)
            }
        };
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let half_thumb = self.style.thumb_diameter * 0.5;
        let value = self.value();
        let frac = self.range.fraction(value);

        match self.orientation {
            SliderOrientation::Horizontal => {
                let track_y = (size.height - self.style.track_thickness) * 0.5;
                let track = Rect::from_xywh(
                    half_thumb,
                    track_y,
                    (size.width - 2.0 * half_thumb).max(0.0),
                    self.style.track_thickness,
                );
                ctx.fill_rounded_rect(
                    track,
                    self.style.track_corner_radius,
                    self.style.track_color,
                );
                let fill = Rect::from_xywh(
                    track.origin.x,
                    track.origin.y,
                    track.size.width * frac,
                    track.size.height,
                );
                if fill.size.width > 0.0 {
                    ctx.fill_rounded_rect(
                        fill,
                        self.style.track_corner_radius,
                        self.style.fill_color,
                    );
                }
                let thumb_x = track.origin.x + track.size.width * frac;
                self.draw_thumb(ctx, Point::new(thumb_x, size.height * 0.5));
            }
            SliderOrientation::Vertical => {
                let track_x = (size.width - self.style.track_thickness) * 0.5;
                let track = Rect::from_xywh(
                    track_x,
                    half_thumb,
                    self.style.track_thickness,
                    (size.height - 2.0 * half_thumb).max(0.0),
                );
                ctx.fill_rounded_rect(
                    track,
                    self.style.track_corner_radius,
                    self.style.track_color,
                );
                // Higher value = top → fill from bottom toward thumb at frac.
                let fill_height = track.size.height * frac;
                let fill = Rect::from_xywh(
                    track.origin.x,
                    track.origin.y + (track.size.height - fill_height),
                    track.size.width,
                    fill_height,
                );
                if fill.size.height > 0.0 {
                    ctx.fill_rounded_rect(
                        fill,
                        self.style.track_corner_radius,
                        self.style.fill_color,
                    );
                }
                let thumb_y = track.origin.y + (track.size.height - track.size.height * frac);
                self.draw_thumb(ctx, Point::new(size.width * 0.5, thumb_y));
            }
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

    fn cursor_style(&self) -> Option<CursorStyle> {
        Some(if self.disabled {
            CursorStyle::NotAllowed
        } else {
            CursorStyle::Pointer
        })
    }

    fn flexibility(&self) -> Flexibility {
        Flexibility::Flexible { priority: 0 }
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

impl Lifecycle for SliderElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.value_dependency.detach();
    }
}

impl Focusable for SliderElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl Accessible for SliderElement {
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
            // Increment/Decrement is what VoiceOver's adjust gesture and
            // UIA RangeValue stepping arrive as; SetValue carries UIA's
            // absolute RangeValue.SetValue (audit C-030).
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

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        // All three arms funnel through `write_value` — the same
        // quantize/clamp/binding/on_change path as arrow keys and drags
        // (audit C-030). Increments use the keyboard step so the AT
        // adjust gesture moves exactly like an arrow key.
        let step = self.range.keyboard_step();
        match request {
            AccessibilityActionRequest::Increment => {
                self.write_value(self.value() + step);
                EventOutcome::accessibility()
            }
            AccessibilityActionRequest::Decrement => {
                self.write_value(self.value() - step);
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

    fn is_semantic_boundary(&self) -> bool {
        true
    }
}

impl EventHandler for SliderElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                self.focus_visible.set(false);
                EventOutcome::handled()
            }
            // PointerCaptureLost is a defensive reset. Normal matching
            // pointer-up and window-blur cleanup already end the cooperative
            // session; this also covers an explicit host-side capture loss.
            InputEvent::PointerCaptureLost { .. } => {
                self.dragging.set(false);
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
                let cursor = Point::new(*x, *y);
                if !bounds.contains(cursor) {
                    return EventOutcome::ignored();
                }
                if !ctx.request_session(
                    PointerSession::cooperative(
                        PointerId::mouse_button(MouseButton::Left),
                        self.id,
                        cursor,
                        Box::new(SliderDragHandler),
                    )
                    .with_cursor_lock(CursorStyle::Grabbing),
                ) {
                    return EventOutcome::ignored();
                }
                self.dragging.set(true);
                self.apply_drag_at(cursor, bounds);
                EventOutcome::capture_current(ctx)
            }
            // MouseMoved + MouseButton release during an active drag are
            // routed by the dispatcher to the active `SliderDragHandler`
            // (in `interaction::session`); the element only handles the
            // press here.
            _ => EventOutcome::ignored(),
        }
    }
}
